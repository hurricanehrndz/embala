//! Helpers shared by the tests that run `embala build` and open its outputs.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A fresh, empty directory under the target tmp dir.
pub fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run `embala build` for `formats`, writing into `dist/` beside `config`.
pub fn build(config: &Path, formats: &str) -> Output {
    let out = config.parent().unwrap().join("dist");
    Command::new(env!("CARGO_BIN_EXE_embala"))
        .args(["build", "--config"])
        .arg(config)
        .args(["--formats", formats, "--out-dir"])
        .arg(out)
        .output()
        .expect("run embala")
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Entry name -> contents of a zip archive.
pub fn unzip(bytes: Vec<u8>) -> BTreeMap<String, Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut files = BTreeMap::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        files.insert(entry.name().unwrap().to_string(), data);
    }
    files
}

/// The built `hello-0.1.0` setup.exe's payload zip (`dest -> contents`) and
/// install.lua.
pub fn setup_payload(dir: &Path) -> (BTreeMap<String, Vec<u8>>, String) {
    let bytes = fs::read(dir.join("dist/hello-0.1.0-x86_64-setup.exe")).unwrap();
    let trailer = embala_setup_overlay::Trailer::parse(
        &bytes[bytes.len() - embala_setup_overlay::TRAILER_LEN..],
    )
    .unwrap();
    let section = |s: embala_setup_overlay::Section| {
        bytes[s.offset as usize..(s.offset + s.len) as usize].to_vec()
    };
    let install_lua = String::from_utf8(section(trailer.install_lua)).unwrap();
    (unzip(section(trailer.payload_zip)), install_lua)
}
