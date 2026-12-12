//! Read-only Unreal Engine 4 `.pak` archives (version 11, unencrypted index),
//! as shipped by the Definitive Edition trilogy. Entries may be stored,
//! Zlib- or Oodle-compressed; every payload is checked against its SHA-1.
use anyhow::{bail, ensure, Context, Result};
use memmap2::Mmap;
use sha1::{Digest, Sha1};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

const MAGIC: u32 = 0x5A6F_12E1;
const FOOTER: usize = 45 + 5 * 32; // info + five compression method names

pub struct Pak {
    data: Mmap,
    pub mount_point: String,
    methods: Vec<String>,
    /// Full path (mount point excluded) to the entry's header offset.
    pub entries: BTreeMap<String, u64>,
}

/// One entry's stored header.
pub struct EntryInfo {
    pub packed: u64,
    pub size: u64,
    pub method: String,
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(at..at + 4).context("truncated pak")?.try_into()?))
}
fn u64_at(b: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(b.get(at..at + 8).context("truncated pak")?.try_into()?))
}

fn verified<'a>(data: &'a [u8], offset: u64, size: u64, digest: &[u8]) -> Result<&'a [u8]> {
    let (offset, size) = (usize::try_from(offset)?, usize::try_from(size)?);
    let bytes = data.get(offset..offset + size).context("pak block outside the file")?;
    ensure!(Sha1::digest(bytes).as_slice() == digest, "pak checksum failed at {offset}");
    Ok(bytes)
}

/// Reads Unreal FStrings: positive length is UTF-8 (with NUL), negative UTF-16.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}
impl Cursor<'_> {
    fn i32(&mut self) -> Result<i32> {
        let v = u32_at(self.b, self.at)? as i32;
        self.at += 4;
        Ok(v)
    }
    fn string(&mut self) -> Result<String> {
        let n = self.i32()?;
        let s = if n >= 0 {
            let n = n as usize;
            let bytes = self.b.get(self.at..self.at + n).context("truncated pak string")?;
            self.at += n;
            String::from_utf8_lossy(bytes).into_owned()
        } else {
            let n = n.unsigned_abs() as usize * 2;
            let bytes = self.b.get(self.at..self.at + n).context("truncated pak string")?;
            self.at += n;
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        };
        Ok(s.trim_end_matches('\0').to_string())
    }
}

impl Pak {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        // Read-only map; the archive is never written.
        let data = unsafe { Mmap::map(&file) }?;
        ensure!(data.len() > FOOTER, "{} is too small to be a pak", path.display());
        let f = &data[data.len() - FOOTER..];
        let (encrypted, magic, version) = (f[0], u32_at(f, 1)?, u32_at(f, 5)?);
        ensure!(magic == MAGIC, "{} is not an Unreal pak", path.display());
        ensure!(version == 11, "pak version {version} is not supported (only 11)");
        ensure!(encrypted == 0, "encrypted pak indexes are not supported");
        let (offset, size) = (u64_at(f, 9)?, u64_at(f, 17)?);
        let methods = (0..5)
            .map(|i| {
                let raw = &f[45 + i * 32..45 + (i + 1) * 32];
                String::from_utf8_lossy(raw).trim_end_matches('\0').to_string()
            })
            .collect();
        let index = verified(&data, offset, size, &f[25..45])?;

        let mut c = Cursor { b: index, at: 0 };
        let mount_point = c.string()?;
        let count = c.i32()? as usize;
        c.at += 8; // path hash seed
        if c.i32()? != 0 {
            c.at += 8 + 8 + 20; // path hash index: offset, size, hash
        }
        ensure!(c.i32()? != 0, "pak has no full directory index");
        let (dir_offset, dir_size) = (u64_at(index, c.at)?, u64_at(index, c.at + 8)?);
        let directory = verified(&data, dir_offset, dir_size, &index[c.at + 16..c.at + 36])?;
        let encoded = index.get(c.at + 40..).context("truncated pak index")?;

        let mut entries = BTreeMap::new();
        let mut d = Cursor { b: directory, at: 0 };
        for _ in 0..d.i32()? {
            let folder = d.string()?;
            let folder = folder.trim_start_matches('/');
            for _ in 0..d.i32()? {
                let name = format!("{folder}{}", d.string()?);
                let i = d.i32()?;
                ensure!(i >= 0, "pak entries outside the encoded table are not supported");
                let i = i as usize; // offset into the encoded table (after its size field)
                let flags = u32_at(encoded, i)?;
                let at = i + 4 + if flags & 0x3f == 0x3f { 4 } else { 0 };
                let offset = if flags >> 31 != 0 { u32_at(encoded, at)? as u64 } else { u64_at(encoded, at)? };
                entries.insert(name, offset);
            }
        }
        ensure!(entries.len() == count, "pak directory lists {} of {count} entries", entries.len());
        Ok(Pak { data, mount_point, methods, entries })
    }

    fn header(&self, path: &str) -> Result<(usize, EntryInfo, Vec<(u64, u64)>, u32, usize)> {
        let start = *self.entries.get(path).with_context(|| format!("{path} is not in the pak"))? as usize;
        let h = &self.data[..];
        let (packed, size, method) = (u64_at(h, start + 8)?, u64_at(h, start + 16)?, u32_at(h, start + 24)?);
        ensure!(
            u64_at(h, start)? == 0 && packed <= h.len() as u64 && method as usize <= self.methods.len(),
            "{path}: corrupt entry header at {start}"
        );
        let mut at = start + 48;
        let mut blocks = Vec::new();
        if method != 0 {
            let n = u32_at(h, at)? as usize;
            ensure!(n as u64 <= packed.max(1), "{path}: corrupt block count {n}");
            at += 4;
            for k in 0..n {
                blocks.push((u64_at(h, at + k * 16)?, u64_at(h, at + k * 16 + 8)?));
            }
            at += n * 16;
        }
        ensure!(h.get(at) == Some(&0), "{path}: encrypted entries are not supported");
        let block = u32_at(h, at + 1)?;
        let method = match method {
            0 => String::new(),
            m => self.methods.get(m as usize - 1).cloned().unwrap_or_default(),
        };
        Ok((start, EntryInfo { packed, size, method }, blocks, block, at + 5))
    }

    pub fn info(&self, path: &str) -> Result<EntryInfo> {
        Ok(self.header(path)?.1)
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let (start, info, blocks, block, base) = self.header(path)?;
        let digest = &self.data[start + 28..start + 48];
        let payload = verified(&self.data, base as u64, info.packed, digest)?;
        if info.method.is_empty() {
            return Ok(payload.to_vec());
        }
        let size = usize::try_from(info.size)?;
        let mut out = Vec::with_capacity(size);
        for (a, b) in blocks {
            // Block ranges are relative to the entry header.
            let (a, b) = (start + a as usize - base, start + b as usize - base);
            let chunk = payload.get(a..b).with_context(|| format!("{path}: block outside entry"))?;
            let length = (block as usize).min(size - out.len());
            match info.method.as_str() {
                "Oodle" => {
                    let mut dst = vec![0; length];
                    let n = oozextract::Extractor::new()
                        .read_from_slice(chunk, &mut dst)
                        .with_context(|| format!("{path}: Oodle decompression failed"))?;
                    ensure!(n == length, "{path}: Oodle block decoded {n} of {length} bytes");
                    out.extend_from_slice(&dst);
                }
                "Zlib" => {
                    flate2::read::ZlibDecoder::new(chunk).read_to_end(&mut out)?;
                }
                other => bail!("{path}: unsupported compression {other:?}"),
            }
        }
        ensure!(out.len() == size, "{path}: decoded {} of {size} bytes", out.len());
        Ok(out)
    }
}
