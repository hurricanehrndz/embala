//! Directory `src` in `[msi]`, `[nupkg]` and `[setup]`: the tree's regular
//! files ship under `dest`, through the same `embala build` path a user runs,
//! and each installer's payload carries the nested files byte for byte.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod support;
use support::{build, setup_payload, stderr, tmp, unzip};

const EXE: &[u8] = b"MZ app";
const DLL: &[u8] = b"MZ lib";
const DATA: &[u8] = b"data\n";

/// `app/` with `app.exe`, `lib/core.dll`, `share/data/info.txt` (nested two
/// deep) and an empty `share/empty/`, plus an `extras/` tree for a setup
/// component; and a config packaging them in every Windows format.
fn write_fixture(dir: &Path) -> PathBuf {
    for (path, bytes) in [
        ("app/app.exe", EXE),
        ("app/lib/core.dll", DLL),
        ("app/share/data/info.txt", DATA),
        ("extras/tool.exe", EXE),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    fs::create_dir_all(dir.join("app/share/empty")).unwrap();
    let config = dir.join("embala.toml");
    fs::write(
        &config,
        r#"
[package]
name = "hello"
display-name = "Embala Hello"
version = "0.1.0"
identifier = "ca.hrndz.embala.hello"
publisher = "Carlos Hernandez"
description = "directory src fixture"

[msi]
arch = "x86_64"
main-executable = "app.exe"
files = [{ src = "app", dest = "." }]

[nupkg]
style = "embedded"
files = [{ src = "app", dest = "app", shim = false }]

[setup]
arch = "x86_64"
main-executable = "bin/app.exe"
files = [{ src = "app", dest = "bin" }]
components = [{ id = "extras", label = "Extras", files = [{ src = "extras", dest = "extras" }] }]
shortcuts = [{ name = "Tool", target = "extras/tool.exe" }]
"#,
    )
    .unwrap();
    config
}

#[test]
fn directory_srcs_build_into_every_windows_payload() {
    let dir = tmp("dir-src-build");
    let config = write_fixture(&dir);
    let result = build(&config, "msi,nupkg,setup");
    assert!(result.status.success(), "build failed: {}", stderr(&result));

    // setup: the tree under `bin/`, the component's tree gated on its id.
    let (files, install_lua) = setup_payload(&dir);
    assert_eq!(
        files.keys().collect::<Vec<_>>(),
        [
            "bin/app.exe",
            "bin/lib/core.dll",
            "bin/share/data/info.txt",
            "extras/tool.exe"
        ]
    );
    assert_eq!(files["bin/share/data/info.txt"], DATA);
    let gate = install_lua
        .find("if embala.ui.selected(\"extras\") then")
        .expect("component gate");
    let copy = install_lua
        .find("embala.fs.copy(\"extras/tool.exe\"")
        .expect("component copy");
    assert!(gate < copy, "component tree must be gated:\n{install_lua}");
    assert!(
        install_lua[..gate].contains("embala.fs.copy(\"bin/lib/core.dll\""),
        "{install_lua}"
    );

    // nupkg: under tools/, with an .ignore only beside the .exe.
    let nupkg = unzip(fs::read(dir.join("dist/hello-0.1.0.nupkg")).unwrap());
    let tools: Vec<&str> = nupkg
        .keys()
        .filter_map(|k| k.strip_prefix("tools/app/"))
        .collect();
    assert_eq!(
        tools,
        [
            "app.exe",
            "app.exe.ignore",
            "lib/core.dll",
            "share/data/info.txt"
        ]
    );
    assert_eq!(nupkg["tools/app/lib/core.dll"], DLL);

    // msi: the cabinet extracts to the same tree at the install root.
    let extract = dir.join("msi-extract");
    fs::create_dir_all(&extract).unwrap();
    let status = Command::new("msiextract")
        .arg("-C")
        .arg(&extract)
        .arg(dir.join("dist/hello-0.1.0-x86_64.msi"))
        .status()
        .expect("msiextract not on PATH — run tests inside the devenv shell");
    assert!(status.success(), "msiextract failed");
    let info = find_file(&extract, "info.txt").expect("info.txt extracted");
    assert_eq!(fs::read(&info).unwrap(), DATA);
    let root = info.ancestors().nth(3).unwrap();
    assert_eq!(fs::read(root.join("app.exe")).unwrap(), EXE);
    assert_eq!(fs::read(root.join("lib/core.dll")).unwrap(), DLL);
}

#[cfg(unix)]
#[test]
fn a_file_symlink_in_the_tree_ships_its_target_bytes() {
    let dir = tmp("dir-src-symlink");
    let config = write_fixture(&dir);
    fs::write(dir.join("real.txt"), b"through the link").unwrap();
    std::os::unix::fs::symlink(dir.join("real.txt"), dir.join("app/linked.txt")).unwrap();
    let result = build(&config, "setup");
    assert!(result.status.success(), "build failed: {}", stderr(&result));
    let (files, _) = setup_payload(&dir);
    assert_eq!(files["bin/linked.txt"], b"through the link");
}

#[test]
fn main_executable_typo_still_fails_the_build() {
    let dir = tmp("dir-src-typo");
    let config = write_fixture(&dir);
    let text = fs::read_to_string(&config)
        .unwrap()
        .replace("\"bin/app.exe\"", "\"bin/ap.exe\"");
    fs::write(&config, text).unwrap();
    let result = build(&config, "setup");
    assert!(!result.status.success());
    assert!(
        stderr(&result).contains(
            "setup: main-executable \"bin/ap.exe\" is not among the installed file dests"
        ),
        "{}",
        stderr(&result)
    );
    assert!(!dir.join("dist").exists(), "nothing may be written");
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
    }
    None
}
