//! `embala info`: report the identity of a PE or MSI (VERSIONINFO or the
//! Property table) for recipes that need a file's version. Read-only, and fed
//! untrusted vendor installers, so the PE side walks only the headers and the
//! one resource path it needs with bounded reads instead of loading the image.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

const CFB_MAGIC: [u8; 8] = [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
const RT_VERSION: u32 = 16;
/// VERSIONINFO is a few KiB; anything bigger is not one we want to buffer.
const MAX_VERSION_BLOB: u32 = 1 << 20;
/// Real resource directories list a few dozen entries per level.
const MAX_DIR_ENTRIES: u32 = 4096;

pub fn run(path: &Path, json: bool) -> Result<()> {
    let info = read(path).with_context(|| format!("info: {}", path.display()))?;
    if json {
        println!("{info}");
        return Ok(());
    }
    // Human output: the same data as `key: value` lines, `type` first and
    // nested keys prefixed (`strings.ProductName`) so they can't collide.
    println!("type: {}", info["type"].as_str().unwrap_or_default());
    for (key, value) in info.as_object().into_iter().flatten() {
        match value {
            Value::Object(map) => {
                for (name, value) in map {
                    println!("{key}.{name}: {}", value.as_str().unwrap_or_default());
                }
            }
            _ if key == "type" => {}
            Value::String(s) => println!("{key}: {s}"),
            other => println!("{key}: {other}"),
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<Value> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 8];
    let len = read_up_to(&mut file, &mut magic)?;
    if len >= 2 && magic[..2] == *b"MZ" {
        read_pe(path, &mut file)
    } else if len == magic.len() && magic == CFB_MAGIC {
        read_msi(path)
    } else {
        bail!("not a PE or MSI file")
    }
}

/// `read` until `buf` is full or EOF, so short files are a clean mismatch.
fn read_up_to(file: &mut File, buf: &mut [u8]) -> Result<usize> {
    let mut len = 0;
    while len < buf.len() {
        match file.read(&mut buf[len..])? {
            0 => break,
            n => len += n,
        }
    }
    Ok(len)
}

fn read_msi(path: &Path) -> Result<Value> {
    // The msi crate unwraps on some malformed table data and can panic on a
    // crafted package; we don't guard against that here. A fix belongs in the
    // msi crate (or a catch_unwind here if it ever bites a recipe).
    let mut package = msi::open(path).context("not an MSI package")?;
    if !package.has_table("Property") {
        bail!("MSI package has no Property table");
    }
    let properties: BTreeMap<String, String> = package
        .select_rows(msi::Select::table("Property"))?
        .filter_map(|row| Some((row[0].as_str()?.to_string(), row[1].as_str()?.to_string())))
        .collect();
    Ok(json!({ "type": "msi", "properties": properties }))
}

fn read_pe(path: &Path, file: &mut File) -> Result<Value> {
    let mut info = json!({
        "type": "pe",
        "file_version": null,
        "product_version": null,
        "strings": {},
    });
    let Some(blob) = version_blob(file)? else {
        return Ok(info);
    };
    let version = parse_version(&blob).context("invalid VERSIONINFO resource")?;
    info["file_version"] = version.file_version.into();
    info["product_version"] = version.product_version.into();
    // Windows version queries (and sofcat) read the table named by the first
    // Translation entry: `<lang><codepage>` as 8 hex digits. Without a match,
    // fall back to the first table and say so.
    let translation = version
        .translations
        .first()
        .map(|(lang, codepage)| format!("{lang:04x}{codepage:04x}"));
    let matching = translation.as_ref().and_then(|t| {
        version
            .tables
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(t))
    });
    let table = matching.or_else(|| {
        let (key, _) = version.tables.first()?;
        let why = match &translation {
            Some(t) => format!("does not match the first translation {t}"),
            None => "has no translation".to_string(),
        };
        eprintln!(
            "warning: {}: string table key {key} {why}, so Windows version queries may not find these strings",
            path.display(),
        );
        version.tables.first()
    });
    if let Some((_, strings)) = table {
        info["strings"] = json!(strings);
    }
    Ok(info)
}

fn four_part(ms: u32, ls: u32) -> String {
    format!("{}.{}.{}.{}", ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff)
}

/// What `embala info` reports from a VS_VERSIONINFO blob.
struct Version {
    file_version: String,
    product_version: String,
    /// String tables in file order: `(key, strings)`.
    tables: Vec<(String, BTreeMap<String, String>)>,
    /// Translation entries: `(language, codepage)`.
    translations: Vec<(u16, u16)>,
}

/// Parse VS_VERSIONINFO as leniently as Windows' VerQueryValue. WiX Burn
/// bundles write string value lengths in bytes rather than characters and mark
/// text values as binary (wType 0), so a string's value is its declared length
/// clamped to its block, up to the first NUL, whatever its wType. A length of 0
/// reads as "" even with text in the block, as Windows and pefile both do. A
/// length shorter than the text truncates it, as pefile and editpe did; Windows
/// reports the same short length but leaves the rest readable up to the NUL.
/// Only a missing FixedFileInfo fails the parse.
fn parse_version(blob: &[u8]) -> Result<Version> {
    let Some(root) = version_nodes(blob, 0, blob.len()).into_iter().next() else {
        bail!("empty VERSIONINFO");
    };
    let fixed = blob
        .get(root.value_at..(root.value_at + 52).min(root.end))
        .filter(|f| root.value_len == 52 && f.len() == 52)
        .filter(|f| u32_at(f, 0).ok() == Some(0xfeef04bd))
        .context("missing VS_FIXEDFILEINFO")?;
    let mut version = Version {
        file_version: four_part(u32_at(fixed, 8)?, u32_at(fixed, 12)?),
        product_version: four_part(u32_at(fixed, 16)?, u32_at(fixed, 20)?),
        tables: Vec::new(),
        translations: Vec::new(),
    };
    let children_at = root.value_at + usize::from(root.value_len);
    for child in version_nodes(blob, children_at, root.end) {
        let grandchildren = version_nodes(blob, child.value_at, child.end);
        match child.key.as_str() {
            "StringFileInfo" => {
                for table in grandchildren {
                    let strings = version_nodes(blob, table.value_at, table.end)
                        .into_iter()
                        .map(|s| {
                            let end = (s.value_at + usize::from(s.value_len) * 2).min(s.end);
                            let value = utf16_until_nul(&blob[s.value_at.min(end)..end]);
                            (s.key, value)
                        })
                        .collect();
                    version.tables.push((table.key, strings));
                }
            }
            "VarFileInfo" => {
                for var in grandchildren.into_iter().filter(|v| v.key == "Translation") {
                    let end = (var.value_at + usize::from(var.value_len)).min(var.end);
                    let value = &blob[var.value_at.min(end)..end];
                    version
                        .translations
                        .extend(value.as_chunks::<4>().0.iter().map(|c| {
                            (
                                u16::from_le_bytes([c[0], c[1]]),
                                u16::from_le_bytes([c[2], c[3]]),
                            )
                        }));
                }
            }
            // Windows ignores children it doesn't know; so do we.
            _ => {}
        }
    }
    Ok(version)
}

/// One VS_VERSIONINFO node header: `wLength wValueLength wType szKey`, with
/// `end` clamped to the parent and `value_at` the dword after the key.
struct VersionNode {
    key: String,
    value_len: u16,
    value_at: usize,
    end: usize,
}

/// The sibling nodes in `blob[at..end]`. A node whose key has no NUL inside its
/// block is skipped. A node too short for its own header leaves no way to find
/// the next one, so the walk stops there, keeping the nodes before it.
fn version_nodes(blob: &[u8], mut at: usize, end: usize) -> Vec<VersionNode> {
    let mut nodes = Vec::new();
    loop {
        at = at.next_multiple_of(4);
        let Ok(len) = u16_at(blob, at) else { break };
        let node_end = (at + usize::from(len)).min(end);
        if usize::from(len) < 6 || at + 6 > node_end {
            break;
        }
        let units: Vec<u16> = blob[at + 6..node_end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        if let Some(nul) = units.iter().position(|&u| u == 0) {
            nodes.push(VersionNode {
                key: String::from_utf16_lossy(&units[..nul]),
                value_len: u16_at(blob, at + 2).unwrap_or(0),
                value_at: (at + 6 + nul * 2 + 2).next_multiple_of(4),
                end: node_end,
            });
        }
        at = node_end;
    }
    nodes
}

/// UTF-16LE text up to the first NUL (or the end of `bytes`).
fn utf16_until_nul(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn read_at(file: &mut File, offset: u64, buf: &mut [u8]) -> Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
        .with_context(|| format!("truncated PE: {} bytes at {offset:#x}", buf.len()))
}

fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    match b.get(at..at + 2) {
        Some(s) => Ok(u16::from_le_bytes([s[0], s[1]])),
        None => bail!("truncated PE header"),
    }
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    match b.get(at..at + 4) {
        Some(s) => Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
        None => bail!("truncated PE header"),
    }
}

/// Section headers reduced to what RVA → file offset needs.
struct Section {
    rva: u32,
    raw_size: u32,
    raw_offset: u32,
}

fn rva_to_offset(sections: &[Section], rva: u32) -> Result<u64> {
    for s in sections {
        match rva.checked_sub(s.rva) {
            Some(delta) if delta < s.raw_size => {
                return Ok(u64::from(s.raw_offset) + u64::from(delta));
            }
            _ => {}
        }
    }
    bail!("resource RVA {rva:#x} is outside every section")
}

/// Raw RT_VERSION blob: root → type 16 → first name → first language → data.
/// `None` when the PE has no resource directory or no RT_VERSION entry.
/// File offsets are u64 sums of u32 fields, so they cannot overflow.
fn version_blob(file: &mut File) -> Result<Option<Vec<u8>>> {
    let mut dos = [0u8; 64];
    read_at(file, 0, &mut dos)?;
    let pe = u64::from(u32_at(&dos, 0x3c)?);

    let mut coff = [0u8; 24];
    read_at(file, pe, &mut coff)?;
    if coff[..4] != *b"PE\0\0" {
        bail!("missing PE signature");
    }
    let section_count = u16_at(&coff, 6)?;
    let optional_size = u16_at(&coff, 20)?;

    let mut optional = vec![0u8; usize::from(optional_size)];
    read_at(file, pe + 24, &mut optional)?;
    let (count_at, dirs_at) = match u16_at(&optional, 0)? {
        0x10b => (92, 96),
        0x20b => (108, 112),
        magic => bail!("unknown optional header magic {magic:#x}"),
    };
    if u32_at(&optional, count_at)? <= 2 {
        return Ok(None);
    }
    let resource_rva = u32_at(&optional, dirs_at + 16)?;
    if resource_rva == 0 {
        return Ok(None);
    }

    let mut table = vec![0u8; usize::from(section_count) * 40];
    read_at(file, pe + 24 + u64::from(optional_size), &mut table)?;
    let sections = table
        .as_chunks::<40>()
        .0
        .iter()
        .map(|h| {
            Ok(Section {
                rva: u32_at(h, 12)?,
                raw_size: u32_at(h, 16)?,
                raw_offset: u32_at(h, 20)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let root = rva_to_offset(&sections, resource_rva)?;

    // Fixed depth 3, no recursion. Subdirectory offsets are relative to the
    // resource root; the high bit marks a subdirectory.
    let Some(by_type) = dir_entry(file, root, Some(RT_VERSION))? else {
        return Ok(None);
    };
    let by_name = subdir(root, by_type)?;
    let Some(by_lang) = dir_entry(file, by_name, None)? else {
        return Ok(None);
    };
    let by_lang = subdir(root, by_lang)?;
    let Some(data) = dir_entry(file, by_lang, None)? else {
        return Ok(None);
    };
    if data & 0x8000_0000 != 0 {
        bail!("RT_VERSION resource nests deeper than three levels");
    }

    let mut entry = [0u8; 16];
    read_at(file, root + u64::from(data), &mut entry)?;
    let (data_rva, size) = (u32_at(&entry, 0)?, u32_at(&entry, 4)?);
    if size > MAX_VERSION_BLOB {
        bail!("VERSIONINFO resource is {size} bytes, over the {MAX_VERSION_BLOB} limit");
    }
    let mut blob = vec![0u8; size as usize];
    read_at(file, rva_to_offset(&sections, data_rva)?, &mut blob)?;
    Ok(Some(blob))
}

fn subdir(root: u64, entry: u32) -> Result<u64> {
    if entry & 0x8000_0000 == 0 {
        bail!("resource entry should be a subdirectory");
    }
    Ok(root + u64::from(entry & 0x7fff_ffff))
}

/// Offset field of the entry with ID `id` (or the first entry when `None`)
/// in the resource directory at `dir`.
fn dir_entry(file: &mut File, dir: u64, id: Option<u32>) -> Result<Option<u32>> {
    let mut header = [0u8; 16];
    read_at(file, dir, &mut header)?;
    let named = u32::from(u16_at(&header, 12)?);
    let ids = u32::from(u16_at(&header, 14)?);
    let count = named + ids;
    if count > MAX_DIR_ENTRIES {
        bail!("resource directory has {count} entries, over the {MAX_DIR_ENTRIES} limit");
    }
    let mut entries = vec![0u8; count as usize * 8];
    read_at(file, dir + 16, &mut entries)?;
    let mut entries = entries.as_chunks::<8>().0.iter();
    let found = match id {
        None => entries.next(),
        // Named entries come first; IDs follow with the high bit clear.
        Some(id) => entries
            .skip(named as usize)
            .find(|e| e[..4] == id.to_le_bytes()),
    };
    found.map(|e| u32_at(e, 4)).transpose()
}
