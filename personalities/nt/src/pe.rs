//! PE32+ (x86-64) images: headers, sections, imports, exports and base
//! relocations. Input is untrusted: every offset is bounds-checked and a
//! malformed image is an error.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeError {
    NotPe,
    Unsupported,
    Malformed,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub read: bool,
    pub write: bool,
    pub exec: bool,
}

#[derive(Debug, Clone)]
pub enum ImportName {
    Name(String),
    Ordinal(u16),
}

#[derive(Debug, Clone)]
pub struct Import {
    pub dll: String,
    /// (RVA of the IAT slot to fill, what to put there)
    pub symbols: Vec<(u32, ImportName)>,
}

#[derive(Debug, Clone)]
pub struct Image {
    pub machine: u16,
    pub is_dll: bool,
    pub image_base: u64,
    pub image_size: u32,
    pub headers_size: u32,
    pub entry: u32,
    pub stack_reserve: u64,
    pub sections: Vec<Section>,
    pub imports: Vec<Import>,
    /// Export directory (RVA, size), resolved on demand by `export`.
    pub export_dir: (u32, u32),
    /// Base relocation directory (RVA, size).
    pub reloc_dir: (u32, u32),
    pub subsystem: u16,
}

pub const MACHINE_AMD64: u16 = 0x8664;

fn u16_at(b: &[u8], o: usize) -> Result<u16, PeError> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or(PeError::Malformed)
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, PeError> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or(PeError::Malformed)
}
fn u64_at(b: &[u8], o: usize) -> Result<u64, PeError> {
    Ok(u32_at(b, o)? as u64 | (u32_at(b, o + 4)? as u64) << 32)
}
fn cstr(b: &[u8], o: usize) -> Result<String, PeError> {
    let s = b.get(o..).ok_or(PeError::Malformed)?;
    let end = s.iter().take(512).position(|&c| c == 0).ok_or(PeError::Malformed)?;
    core::str::from_utf8(&s[..end]).map(String::from).map_err(|_| PeError::Malformed)
}

/// Whether these bytes start a PE image ("MZ" with a "PE\0\0" header).
pub fn is_pe(b: &[u8]) -> bool {
    b.len() >= 0x40 && &b[..2] == b"MZ" && {
        let o = u32::from_le_bytes([b[0x3C], b[0x3D], b[0x3E], b[0x3F]]) as usize;
        b.get(o..o + 4) == Some(b"PE\0\0")
    }
}

impl Image {
    /// File offset of an RVA (in the headers or a section's raw data).
    pub fn file_offset(&self, rva: u32) -> Option<usize> {
        if rva < self.headers_size {
            return Some(rva as usize);
        }
        self.sections.iter().find_map(|s| {
            let in_raw = rva >= s.rva && rva - s.rva < s.raw_size;
            in_raw.then(|| (s.raw_offset + (rva - s.rva)) as usize)
        })
    }

    pub fn parse(b: &[u8]) -> Result<Image, PeError> {
        if !is_pe(b) {
            return Err(PeError::NotPe);
        }
        let pe = u32_at(b, 0x3C)? as usize;
        let coff = pe + 4;
        let machine = u16_at(b, coff)?;
        let nsections = u16_at(b, coff + 2)? as usize;
        let opt_size = u16_at(b, coff + 16)? as usize;
        let characteristics = u16_at(b, coff + 18)?;
        let opt = coff + 20;
        if u16_at(b, opt)? != 0x20B {
            return Err(PeError::Unsupported); // only PE32+
        }
        if machine != MACHINE_AMD64 {
            return Err(PeError::Unsupported);
        }
        let entry = u32_at(b, opt + 16)?;
        let image_base = u64_at(b, opt + 24)?;
        let image_size = u32_at(b, opt + 56)?;
        let headers_size = u32_at(b, opt + 60)?;
        let subsystem = u16_at(b, opt + 68)?;
        let stack_reserve = u64_at(b, opt + 72)?;
        let ndirs = u32_at(b, opt + 108)? as usize;
        let dir = |i: usize| -> Result<(u32, u32), PeError> {
            if i >= ndirs {
                return Ok((0, 0));
            }
            Ok((u32_at(b, opt + 112 + 8 * i)?, u32_at(b, opt + 116 + 8 * i)?))
        };
        let (export_dir, import_dir, reloc_dir) = (dir(0)?, dir(1)?, dir(5)?);
        if image_size == 0 || image_size > 256 << 20 || image_base % 0x1_0000 != 0 {
            return Err(PeError::Malformed);
        }
        let mut sections = Vec::new();
        let sh = opt + opt_size;
        for i in 0..nsections.min(96) {
            let o = sh + 40 * i;
            let raw_name = b.get(o..o + 8).ok_or(PeError::Malformed)?;
            let end = raw_name.iter().position(|&c| c == 0).unwrap_or(8);
            let flags = u32_at(b, o + 36)?;
            let s = Section {
                name: String::from_utf8_lossy(&raw_name[..end]).into(),
                virtual_size: u32_at(b, o + 8)?,
                rva: u32_at(b, o + 12)?,
                raw_size: u32_at(b, o + 16)?,
                raw_offset: u32_at(b, o + 20)?,
                exec: flags & 0x2000_0000 != 0,
                read: flags & 0x4000_0000 != 0,
                write: flags & 0x8000_0000 != 0,
            };
            if s.rva.checked_add(s.virtual_size.max(s.raw_size)).is_none_or(|e| e > image_size)
                || (s.raw_size > 0 && (s.raw_offset as usize).checked_add(s.raw_size as usize).is_none_or(|e| e > b.len()))
            {
                return Err(PeError::Malformed);
            }
            sections.push(s);
        }
        let mut img = Image {
            machine,
            is_dll: characteristics & 0x2000 != 0,
            image_base,
            image_size,
            headers_size,
            entry,
            stack_reserve,
            sections,
            imports: Vec::new(),
            export_dir,
            reloc_dir,
            subsystem,
        };
        img.imports = img.parse_imports(b, import_dir.0)?;
        Ok(img)
    }

    fn parse_imports(&self, b: &[u8], rva: u32) -> Result<Vec<Import>, PeError> {
        let mut out = Vec::new();
        if rva == 0 {
            return Ok(out);
        }
        let mut d = self.file_offset(rva).ok_or(PeError::Malformed)?;
        for _ in 0..256 {
            let (ilt, name, iat) = (u32_at(b, d)?, u32_at(b, d + 12)?, u32_at(b, d + 16)?);
            if name == 0 && iat == 0 {
                break;
            }
            let dll = cstr(b, self.file_offset(name).ok_or(PeError::Malformed)?)?;
            let lookup = if ilt != 0 { ilt } else { iat };
            let mut t = self.file_offset(lookup).ok_or(PeError::Malformed)?;
            let mut symbols = Vec::new();
            for i in 0..65536u32 {
                let e = u64_at(b, t)?;
                if e == 0 {
                    break;
                }
                let what = if e & (1 << 63) != 0 {
                    ImportName::Ordinal(e as u16)
                } else {
                    let hint_name = self.file_offset(e as u32).ok_or(PeError::Malformed)?;
                    ImportName::Name(cstr(b, hint_name + 2)?)
                };
                symbols.push((iat + 8 * i, what));
                t += 8;
            }
            out.push(Import { dll, symbols });
            d += 20;
        }
        Ok(out)
    }

    /// An exported symbol's RVA (by name or ordinal), or a forwarder
    /// ("DLL.Name") as Err-free `Export::Forward`.
    pub fn export(&self, b: &[u8], what: &ImportName) -> Option<Export> {
        let (rva, size) = self.export_dir;
        if rva == 0 {
            return None;
        }
        let d = self.file_offset(rva)?;
        let base = u32_at(b, d + 16).ok()?;
        let nfuncs = u32_at(b, d + 20).ok()?;
        let nnames = u32_at(b, d + 24).ok()?;
        let funcs = self.file_offset(u32_at(b, d + 28).ok()?)?;
        let names = self.file_offset(u32_at(b, d + 32).ok()?)?;
        let ords = self.file_offset(u32_at(b, d + 36).ok()?)?;
        let index = match what {
            ImportName::Ordinal(o) => (*o as u32).checked_sub(base)?,
            ImportName::Name(n) => {
                let i = (0..nnames).find(|&i| {
                    u32_at(b, names + 4 * i as usize)
                        .ok()
                        .and_then(|r| self.file_offset(r))
                        .and_then(|o| cstr(b, o).ok())
                        .is_some_and(|s| &s == n)
                })?;
                u16_at(b, ords + 2 * i as usize).ok()? as u32
            }
        };
        if index >= nfuncs {
            return None;
        }
        let f = u32_at(b, funcs + 4 * index as usize).ok()?;
        if f >= rva && f < rva + size {
            return Some(Export::Forward(cstr(b, self.file_offset(f)?).ok()?));
        }
        Some(Export::Rva(f))
    }

    /// Base relocations: (RVA, kind) with kind 10 = DIR64, 3 = HIGHLOW.
    pub fn relocations(&self, b: &[u8]) -> Result<Vec<(u32, u8)>, PeError> {
        let (rva, size) = self.reloc_dir;
        let mut out = Vec::new();
        if rva == 0 || size == 0 {
            return Ok(out);
        }
        let start = self.file_offset(rva).ok_or(PeError::Malformed)?;
        let mut o = start;
        while o + 8 <= start + size as usize {
            let page = u32_at(b, o)?;
            let block = u32_at(b, o + 4)? as usize;
            if block < 8 {
                break;
            }
            for i in 0..(block - 8) / 2 {
                let e = u16_at(b, o + 8 + 2 * i)?;
                let kind = (e >> 12) as u8;
                if kind != 0 {
                    out.push((page + (e & 0xFFF) as u32, kind));
                }
            }
            o += block;
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub enum Export {
    Rva(u32),
    Forward(String),
}
