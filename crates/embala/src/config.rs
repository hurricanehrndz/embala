//! `embala.toml` schema and validation.

// Section fields go live as each backend consumes them; until every backend
// exists the compiler sees some as unread.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    pub package: Package,
    pub msi: Option<MsiSection>,
    pub app: Option<AppSection>,
    pub pkg: Option<PkgSection>,
    pub nupkg: Option<NupkgSection>,
    pub setup: Option<SetupSection>,
    pub sign: Option<SignSection>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Package {
    pub name: String,
    pub display_name: String,
    pub version: String,
    pub identifier: String,
    pub publisher: String,
    pub description: String,
    pub homepage: Option<String>,
    pub license: Option<String>,
    pub copyright: Option<String>,
    pub tags: Option<Vec<String>>,
    pub icon: Option<PathBuf>,
    #[serde(default)]
    pub require_license_acceptance: bool,
}

/// A payload file: `src` is resolved relative to the config file's directory,
/// `dest` is the format-specific install-relative path.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    /// A file, or a directory whose regular files install under `dest`
    /// (`"."` for the install directory itself). See [`expand_dirs`].
    pub src: PathBuf,
    pub dest: String,
    /// Drop the entry from the build when `src` is not found.
    #[serde(default)]
    pub optional: bool,
}

/// A `[pkg]` payload file: a [`FileEntry`] plus an optional install mode. Its
/// own type so `mode` fails to parse in formats that cannot honor it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PkgFileEntry {
    /// A file, or a directory whose tree installs under `dest` (`"."` for
    /// the install location itself); symlinks inside it ship as symlinks.
    pub src: PathBuf,
    pub dest: String,
    /// Permission bits, e.g. `0o600`. Absent: `0o755` if `src` is
    /// executable, else `0o644`. Not allowed on a directory `src`.
    #[serde(default, deserialize_with = "permission_bits")]
    pub mode: Option<u32>,
    /// Drop the entry from the build when `src` is not found.
    #[serde(default)]
    pub optional: bool,
}

/// What [`drop_absent`] and [`expand_dirs`] need from a payload entry type.
trait Payload {
    fn src(&self) -> &Path;
    fn dest(&self) -> &str;
    fn optional(&self) -> bool;
}

impl FileEntry {
    /// For [`expand_dirs`]: a tree file is not optional, since its directory
    /// was present.
    fn tree_file(&self, src: PathBuf, dest: String) -> Self {
        FileEntry {
            src,
            dest,
            optional: false,
        }
    }
}

impl Payload for FileEntry {
    fn src(&self) -> &Path {
        &self.src
    }
    fn dest(&self) -> &str {
        &self.dest
    }
    fn optional(&self) -> bool {
        self.optional
    }
}

impl Payload for PkgFileEntry {
    fn src(&self) -> &Path {
        &self.src
    }
    fn dest(&self) -> &str {
        &self.dest
    }
    fn optional(&self) -> bool {
        self.optional
    }
}

/// An `optional` entry [`drop_absent`] removed: its dest and resolved src.
struct Dropped {
    dest: String,
    src: PathBuf,
}

/// Remove every `optional` entry whose `src` (resolved against `base`) is not
/// found, printing one note per skip to stderr. Returns what was removed.
fn drop_absent<T: Payload>(section: &str, files: &mut Vec<T>, base: &Path) -> Result<Vec<Dropped>> {
    let mut dropped = Vec::new();
    let mut kept = Vec::with_capacity(files.len());
    for file in files.drain(..) {
        let src = base.join(file.src());
        if file.optional() && optional_src_absent(&src)? {
            eprintln!("{section}: skipped optional {} (not found)", src.display());
            dropped.push(Dropped {
                dest: file.dest().to_string(),
                src,
            });
        } else {
            kept.push(file);
        }
    }
    *files = kept;
    Ok(dropped)
}

/// Whether an optional `src` is absent. Only "not found" counts as absent:
/// the probe is `symlink_metadata`, not `exists`/`try_exists`, because those
/// follow symlinks and report a dangling one as absent. A dangling symlink,
/// at `src` or at its nearest existing ancestor, is a broken build input, so
/// it is an error, as is a present `src` that is neither a regular file nor a
/// directory, or any other I/O error (e.g. permission denied).
fn optional_src_absent(src: &Path) -> Result<bool> {
    use std::io::ErrorKind::NotFound;
    // With a trailing separator or `.`, lstat follows a final symlink and a
    // dangling one reads as NotFound.
    let src = trim_trailing(src);
    match std::fs::symlink_metadata(src) {
        Ok(_) => {
            let meta = std::fs::metadata(src).map_err(|e| match e.kind() {
                NotFound => anyhow::anyhow!("optional src {} is a dangling symlink", src.display()),
                _ => {
                    anyhow::Error::new(e).context(format!("reading optional src {}", src.display()))
                }
            })?;
            if !(meta.is_file() || meta.is_dir()) {
                bail!(
                    "optional src {} is not a regular file or directory",
                    src.display()
                );
            }
            Ok(false)
        }
        Err(e) if e.kind() == NotFound => {
            // A dangling symlinked parent directory also surfaces as
            // NotFound for `src`; catch it at the nearest existing ancestor.
            let nearest = src
                .ancestors()
                .skip(1)
                .find(|a| std::fs::symlink_metadata(a).is_ok());
            if let Some(link) = nearest {
                if link.is_symlink() && std::fs::metadata(link).is_err() {
                    bail!(
                        "optional src {}: ancestor {} is a dangling symlink",
                        src.display(),
                        link.display()
                    );
                }
            }
            Ok(true)
        }
        Err(e) => Err(e).with_context(|| format!("reading optional src {}", src.display())),
    }
}

/// `path` without trailing separators or `.` components, never trimming into
/// its prefix or root (`/`, `C:\`, `\\server\share\`, `\\?\C:\`). This strips
/// text rather than rebuilding from `components()`: `PathBuf::push` re-parses
/// each component, so on Windows `C:\stage\c:credentials` would collapse to the
/// drive-relative `c:credentials`. Separators are `/` on Unix and `/` or `\`
/// on Windows, except that verbatim (`\\?\`) paths use only `\` and keep `.`
/// literally, as `components()` treats them.
fn trim_trailing(path: &Path) -> &Path {
    use std::path::Component;
    let bytes = path.as_os_str().as_encoded_bytes();
    let (mut floor, verbatim) = match path.components().next() {
        Some(Component::Prefix(p)) => (p.as_os_str().len(), p.kind().is_verbatim()),
        _ => (0, false),
    };
    let is_sep = |b: u8| (b == b'\\' && cfg!(windows)) || (b == b'/' && !verbatim);
    if bytes.get(floor).is_some_and(|&b| is_sep(b)) {
        floor += 1;
    }
    let mut end = bytes.len();
    while end > floor {
        let last = bytes[end - 1];
        let dot_component = last == b'.' && !verbatim && end >= 2 && is_sep(bytes[end - 2]);
        if !is_sep(last) && !dot_component {
            break;
        }
        end -= 1;
    }
    // SAFETY: the bytes come from `as_encoded_bytes` and are cut immediately
    // before an ASCII `/`, `\` or `.`, a boundary the encoding allows.
    Path::new(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[..end]) })
}

/// Fail when a config field names a dest only a skipped optional entry
/// provided, or one inside a skipped optional directory's dest, instead of
/// building a package that points at nothing. `kept` is every dest still in
/// the build, after [`expand_dirs`] (another entry may provide the same dest).
/// A skipped entry with dest `"."` could have held any dest, so it is named
/// only as a possible cause.
fn ensure_not_dropped<'a>(
    section: &str,
    dropped: &[Dropped],
    kept: &[&str],
    refs: impl IntoIterator<Item = (String, &'a str)>,
) -> Result<()> {
    for (field, dest) in refs {
        if kept.contains(&dest) {
            continue;
        }
        let inside = |d: &&Dropped| {
            d.dest == dest
                || dest
                    .strip_prefix(d.dest.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        if let Some(d) = dropped.iter().find(inside) {
            bail!(
                "{section}: {field} {dest:?} is an optional file that was absent ({} not found)",
                d.src.display()
            );
        }
        if let Some(d) = dropped.iter().find(|d| d.dest == ".") {
            bail!(
                "{section}: {field} {dest:?} is not installed; it may have been inside \
                 optional {} (not found)",
                d.src.display()
            );
        }
    }
    Ok(())
}

/// Rewrite `dest` (a file dest, or a field naming one) in one spelling: `\`
/// as `/`, without empty or `.` segments (so no `./`, trailing `/` or `//`);
/// `"."` when nothing is left, meaning the install directory itself. Empty
/// and absolute dests are errors; `..` and drive letters are left for the
/// format writers to reject.
fn normalize_dest(section: &str, field: &str, dest: &mut String) -> Result<()> {
    if dest.is_empty() {
        bail!("{section}: {field} must not be empty (\".\" is the install directory)");
    }
    if dest.starts_with(['/', '\\']) {
        bail!("{section}: {field} {dest:?} must be relative to the install directory");
    }
    let slashed = dest.replace('\\', "/");
    let segments: Vec<&str> = slashed
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    *dest = if segments.is_empty() {
        ".".to_string()
    } else {
        segments.join("/")
    };
    Ok(())
}

/// [`normalize_dest`] on every entry's dest.
fn normalize_file_dests<'a>(
    section: &str,
    dests: impl IntoIterator<Item = &'a mut String>,
) -> Result<()> {
    dests
        .into_iter()
        .try_for_each(|dest| normalize_dest(section, "dest", dest))
}

/// Replace each entry
/// whose `src` (resolved against `base`) is a directory with one entry per
/// regular file in its tree, made by `child(entry, src, dest)`: `src` is the
/// entry's own `src` joined with the file's relative path, `dest` is
/// `dest/rel` (just `rel` for `dest = "."`). Files are sorted by path, file
/// symlinks ship their target's bytes, and empty directories are skipped. A
/// src that does not exist is an error (absent optional ones are already
/// dropped).
fn expand_dirs<T: Payload>(
    section: &str,
    files: &mut Vec<T>,
    base: &Path,
    child: impl Fn(&T, PathBuf, String) -> T,
) -> Result<()> {
    let mut expanded = Vec::with_capacity(files.len());
    for file in files.drain(..) {
        let src = base.join(file.src());
        let dest = file.dest().to_string();
        // `metadata`, not `symlink_metadata`: a top-level src that is a
        // symlink to a directory is followed, as `[pkg]` does.
        let meta = std::fs::metadata(&src).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                anyhow::anyhow!("{section}: payload src {} does not exist", src.display())
            }
            _ => anyhow::Error::new(e).context(format!("reading {}", src.display())),
        })?;
        if !meta.is_dir() {
            if dest == "." {
                bail!(
                    "{section}: dest \".\" needs a directory src, but {} is not one",
                    src.display()
                );
            }
            expanded.push(file);
            continue;
        }
        let mut rels = Vec::new();
        walk_files(&src, "", &mut rels)?;
        if rels.is_empty() {
            bail!("{section}: directory src {} has no files", src.display());
        }
        rels.sort();
        for rel in rels {
            let tree_dest = match dest.as_str() {
                "." => rel.clone(),
                dir => format!("{dir}/{rel}"),
            };
            expanded.push(child(&file, file.src().join(&rel), tree_dest));
        }
    }
    *files = expanded;
    Ok(())
}

/// Append the `/`-joined paths (under `prefix`) of every regular file in
/// `dir`'s tree. A symlink to a file counts as that file; a dangling one, one
/// to a directory, and any special file are errors, as is a non-UTF-8 name.
fn walk_files(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
    let mut entries = std::fs::read_dir(dir)
        .and_then(|d| d.collect::<std::io::Result<Vec<_>>>())
        .with_context(|| format!("reading directory {}", dir.display()))?;
    // Sorted so which error surfaces first does not depend on readdir order.
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(name) = entry.file_name().into_string() else {
            bail!("src path {} is not valid UTF-8", path.display());
        };
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let mut file_type = entry.file_type()?;
        if file_type.is_symlink() {
            file_type = match std::fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => bail!(
                    "{} is a symlink to a directory; only file symlinks are followed",
                    path.display()
                ),
                Ok(meta) => meta.file_type(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    bail!("{} is a dangling symlink", path.display())
                }
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
            };
        }
        if file_type.is_dir() {
            walk_files(&path, &rel, out)?;
        } else if file_type.is_file() {
            out.push(rel);
        } else {
            bail!("{} is not a regular file or directory", path.display());
        }
    }
    Ok(())
}

/// Fail on two entries with the same dest, or a file at another's parent
/// directory (`a` and `a/z.dll`), ignoring case: Windows paths are
/// case-insensitive, so `Foo.dll` and `foo.dll` would overwrite each other.
/// Expects dests already normalized by [`normalize_dest`].
fn ensure_unique_dests<'a>(section: &str, dests: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut seen = std::collections::BTreeMap::new();
    for dest in dests {
        if seen.insert(dest.to_lowercase(), dest).is_some() {
            bail!("{section}: two files share the dest {dest:?} (case-insensitively)");
        }
    }
    for (lower, dest) in &seen {
        for (i, _) in lower.match_indices('/') {
            if let Some(file) = seen.get(&lower[..i]) {
                bail!("{section}: dest {file:?} is a file, but {dest:?} needs it as a directory");
            }
        }
    }
    Ok(())
}

/// A `[pkg]` directory declared to set its mode or to ship it empty.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PkgDirEntry {
    pub dest: String,
    /// Permission bits, e.g. `0o700`. Absent: `0o755`.
    #[serde(default, deserialize_with = "permission_bits")]
    pub mode: Option<u32>,
}

/// Accept only `0o000`-`0o777`: setuid, setgid and sticky are not supported.
fn permission_bits<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u32>, D::Error> {
    let mode = u32::deserialize(deserializer)?;
    if mode > 0o777 {
        return Err(serde::de::Error::custom(format!(
            "mode {mode:#o} must be permission bits only (0o000-0o777)"
        )));
    }
    Ok(Some(mode))
}

/// Windows Installer only supports 64-bit targets in embala; 32-bit configs
/// are rejected at parse time (unknown variant).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum MsiArch {
    #[serde(rename = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    Aarch64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct MsiSection {
    pub arch: MsiArch,
    pub files: Vec<FileEntry>,
    pub main_executable: String,
    /// Installs `executable` (default `main-executable`) as a Windows service
    /// (ServiceInstall/ServiceControl tables; name rules are checked by
    /// embala-msi).
    pub service: Option<MsiService>,
    /// Append the install directory to the system PATH.
    #[serde(default)]
    pub add_to_path: bool,
    /// Registry values written on install and removed on uninstall (key and
    /// value rules are checked by embala-msi).
    #[serde(default)]
    pub registry: Vec<MsiRegistryValue>,
}

/// Only HKLM: the MSI is per-machine, and when it is installed as SYSTEM
/// HKCU is SYSTEM's own hive, not the user's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum RegistryRoot {
    #[serde(rename = "HKLM")]
    Hklm,
}

/// A TOML string is a REG_SZ (MSI formatted string), an integer a REG_DWORD.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum RegistryData {
    String(String),
    Integer(i32),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct MsiRegistryValue {
    pub root: RegistryRoot,
    pub key: String,
    /// Absent: the key's default value.
    pub name: Option<String>,
    pub value: RegistryData,
}

impl MsiSection {
    /// [`normalize_dest`] on file dests and the fields naming one.
    fn normalize(&mut self) -> Result<()> {
        normalize_file_dests("msi", self.files.iter_mut().map(|f| &mut f.dest))?;
        normalize_dest("msi", "main-executable", &mut self.main_executable)?;
        if let Some(executable) = self.service.as_mut().and_then(|s| s.executable.as_mut()) {
            normalize_dest("msi", "service executable", executable)?;
        }
        Ok(())
    }

    /// Drop absent optional files and expand directory srcs into their
    /// files; `main-executable` and the service executable must not name a
    /// dropped file.
    pub fn drop_absent_optional(&mut self, base: &Path) -> Result<()> {
        let dropped = drop_absent("msi", &mut self.files, base)?;
        expand_dirs("msi", &mut self.files, base, FileEntry::tree_file)?;
        let kept: Vec<&str> = self.files.iter().map(|f| f.dest.as_str()).collect();
        ensure_unique_dests("msi", kept.iter().copied())?;
        let service = self.service.as_ref().and_then(|s| s.executable.as_deref());
        ensure_not_dropped(
            "msi",
            &dropped,
            &kept,
            [("main-executable".to_string(), self.main_executable.as_str())]
                .into_iter()
                .chain(service.map(|e| ("service executable".to_string(), e))),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceStart {
    Auto,
    Demand,
    Disabled,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct MsiService {
    pub name: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub start: ServiceStart,
    pub arguments: Option<String>,
    /// Dest of the file the service runs; defaults to `main-executable`.
    pub executable: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct AppSection {
    pub executable: PathBuf,
    pub icon: Option<PathBuf>,
    pub minimum_system_version: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct PkgSection {
    /// Marks the package installable into the user's home directory
    /// (`installer -target CurrentUserHomeDirectory`) — the sudo-free test hook.
    #[serde(default)]
    pub enable_user_home: bool,
    /// `[[pkg.component]]` tables, in install order. Without any, the flat
    /// payload keys below form one implicit component named after the
    /// package; mixing the two is an error.
    #[serde(default)]
    pub component: Vec<PkgComponent>,
    #[serde(default)]
    pub files: Vec<PkgFileEntry>,
    /// Directories to create with an explicit mode, even if empty.
    #[serde(default)]
    pub directories: Vec<PkgDirEntry>,
    pub install_location: Option<String>,
    /// `pkgbuild --scripts` directory (relative to the config dir): packed
    /// whole; top-level `preinstall`/`postinstall` run as install hooks.
    pub scripts: Option<PathBuf>,
}

/// One `[[pkg.component]]`: its own receipt, install location and scripts.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct PkgComponent {
    /// Names the inner `<name>.pkg`; also the identifier suffix.
    pub name: String,
    /// Receipt id; defaults to `<package.identifier>.<name>`. Set it to keep
    /// the receipts of an existing pkgbuild setup.
    pub identifier: Option<String>,
    pub install_location: String,
    pub files: Vec<PkgFileEntry>,
    #[serde(default)]
    pub directories: Vec<PkgDirEntry>,
    pub scripts: Option<PathBuf>,
}

impl PkgSection {
    /// Flat payload keys and `[[pkg.component]]` are exclusive, and one of
    /// them must be present. The layout rules live in `embala_pkg::validate`.
    fn check_shape(&self) -> Result<()> {
        let flat = !self.files.is_empty()
            || !self.directories.is_empty()
            || self.install_location.is_some()
            || self.scripts.is_some();
        match (flat, self.component.is_empty()) {
            (true, false) => bail!(
                "pkg: use either files/directories/install-location/scripts directly under \
                 [pkg] or [[pkg.component]] tables, not both"
            ),
            (false, true) => {
                bail!("pkg: needs files and install-location, or [[pkg.component]] tables")
            }
            (true, true) if self.install_location.is_none() => {
                bail!("pkg: install-location is required")
            }
            _ => {}
        }
        for component in &self.component {
            if let Some(id) = &component.identifier {
                if !is_reverse_dns(id) {
                    bail!(
                        "pkg: component {:?} identifier must be reverse-DNS-like, e.g. \
                         com.example.app (got {id:?})",
                        component.name
                    );
                }
            }
        }
        Ok(())
    }

    /// Drop absent optional files, per component. Nothing else in `[pkg]`
    /// names a file dest.
    pub fn drop_absent_optional(&mut self, base: &Path) -> Result<()> {
        drop_absent("pkg", &mut self.files, base)?;
        for component in &mut self.component {
            drop_absent("pkg", &mut component.files, base)?;
        }
        Ok(())
    }

    /// The `embala-pkg` spec for this section, with `src` and `scripts`
    /// resolved against `base` (the config file's directory).
    pub fn spec(&self, package: &Package, base: &Path) -> embala_pkg::ProductSpec {
        let component = |name: &str,
                         identifier: String,
                         install_location: &str,
                         files: &[PkgFileEntry],
                         directories: &[PkgDirEntry],
                         scripts: Option<&PathBuf>| embala_pkg::PkgSpec {
            name: name.to_string(),
            identifier,
            version: package.version.clone(),
            install_location: install_location.to_string(),
            files: files
                .iter()
                .map(|f| embala_pkg::FileSpec {
                    src: base.join(&f.src),
                    dest: f.dest.clone(),
                    mode: f.mode,
                })
                .collect(),
            directories: directories
                .iter()
                .map(|d| embala_pkg::DirSpec {
                    dest: d.dest.clone(),
                    mode: d.mode,
                })
                .collect(),
            scripts: scripts.map(|s| base.join(s)),
        };
        let components = if self.component.is_empty() {
            vec![component(
                &package.name,
                package.identifier.clone(),
                self.install_location.as_deref().unwrap_or_default(),
                &self.files,
                &self.directories,
                self.scripts.as_ref(),
            )]
        } else {
            self.component
                .iter()
                .map(|c| {
                    component(
                        &c.name,
                        c.identifier
                            .clone()
                            .unwrap_or_else(|| format!("{}.{}", package.identifier, c.name)),
                        &c.install_location,
                        &c.files,
                        &c.directories,
                        c.scripts.as_ref(),
                    )
                })
                .collect()
        };
        embala_pkg::ProductSpec {
            name: package.name.clone(),
            display_name: package.display_name.clone(),
            enable_user_home: self.enable_user_home,
            components,
        }
    }
}

/// `com.example.app`: two or more non-empty `[A-Za-z0-9-]` segments.
fn is_reverse_dns(id: &str) -> bool {
    let segments: Vec<&str> = id.split('.').collect();
    segments.len() >= 2
        && segments
            .iter()
            .all(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NupkgStyle {
    Embedded,
    Download,
    /// Not a Chocolatey package: scripts under plain names and a guard that
    /// fails `choco install`.
    Plain,
}

/// A `[nupkg]` payload file: a [`FileEntry`] plus Chocolatey's shim switch.
/// Its own type so `shim` fails to parse in `[msi]` and `[setup]`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NupkgFileEntry {
    /// A file, or (except with style "download") a directory whose regular
    /// files install under `dest`, as for [`FileEntry`].
    pub src: PathBuf,
    pub dest: String,
    /// `false` packs an empty `<dest>.ignore` so Chocolatey does not shim the
    /// file. Absent means `true`; kept an `Option` so validation can reject
    /// any `shim` key with style "download". On a directory src it applies
    /// to the tree's `.exe` files, the only ones Chocolatey shims.
    pub shim: Option<bool>,
    /// Drop the entry from the build when `src` is not found.
    #[serde(default)]
    pub optional: bool,
}

impl NupkgFileEntry {
    /// For [`expand_dirs`]: a tree file is not optional (its directory was
    /// present) and inherits `shim`, except that `shim = false` only reaches
    /// `.exe` files: an `.ignore` for anything else would be noise.
    fn tree_file(&self, src: PathBuf, dest: String) -> Self {
        let exe = dest.to_ascii_lowercase().ends_with(".exe");
        NupkgFileEntry {
            src,
            dest,
            shim: self.shim.filter(|&shim| shim || exe),
            optional: false,
        }
    }
}

impl Payload for NupkgFileEntry {
    fn src(&self) -> &Path {
        &self.src
    }
    fn dest(&self) -> &str {
        &self.dest
    }
    fn optional(&self) -> bool {
        self.optional
    }
}

/// `[nupkg].scripts`: the string `"generate"` or a table of the user's own
/// scripts.
#[derive(Debug)]
pub enum NupkgScripts {
    Generate,
    Supplied(NupkgScriptsTable),
}

/// Script paths, relative to the config file's directory.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct NupkgScriptsTable {
    /// Required. An `Option` so a missing `install` is a `nupkg:` validation
    /// error rather than a bare parse error.
    pub install: Option<PathBuf>,
    pub uninstall: Option<PathBuf>,
    pub before_modify: Option<PathBuf>,
}

/// By hand rather than `#[serde(untagged)]`, so a wrong value's error names
/// both accepted forms.
impl<'de> Deserialize<'de> for NupkgScripts {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = NupkgScripts;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(
                    "\"generate\" or a table { install = \"<path>\", uninstall = \"<path>\", \
                     before-modify = \"<path>\" }",
                )
            }

            fn visit_str<E: serde::de::Error>(
                self,
                v: &str,
            ) -> std::result::Result<Self::Value, E> {
                if v == "generate" {
                    Ok(NupkgScripts::Generate)
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Str(v), &self))
                }
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                NupkgScriptsTable::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(NupkgScripts::Supplied)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct NupkgSection {
    pub style: NupkgStyle,
    #[serde(default)]
    pub files: Vec<NupkgFileEntry>,
    pub scripts: Option<NupkgScripts>,
    pub url: Option<String>,
    pub checksum: Option<String>,
    pub project_source_url: Option<String>,
    pub package_source_url: Option<String>,
    pub release_notes: Option<String>,
    pub icon_url: Option<String>,
    pub license_url: Option<String>,
}

impl NupkgSection {
    /// [`normalize_dest`] on file dests, download style's included.
    fn normalize(&mut self) -> Result<()> {
        normalize_file_dests("nupkg", self.files.iter_mut().map(|f| &mut f.dest))
    }

    /// Drop absent optional files and expand directory srcs into their
    /// files. Download style never reads `src`, and validation rejects
    /// `optional` there, so it has nothing to drop or expand.
    pub fn drop_absent_optional(&mut self, base: &Path) -> Result<()> {
        if self.style == NupkgStyle::Download {
            return Ok(());
        }
        drop_absent("nupkg", &mut self.files, base)?;
        expand_dirs("nupkg", &mut self.files, base, NupkgFileEntry::tree_file)?;
        ensure_unique_dests("nupkg", self.files.iter().map(|f| f.dest.as_str()))
    }

    /// The warning `embala build` prints before building this section, if
    /// any. A supplied install without an uninstall is allowed, but nothing
    /// generates the missing uninstall: embala cannot know what the install
    /// did.
    pub fn warning(&self) -> Option<&'static str> {
        match &self.scripts {
            Some(NupkgScripts::Supplied(table)) if table.uninstall.is_none() => Some(
                "nupkg: warning: scripts has no uninstall, so the package has no uninstall script",
            ),
            _ => None,
        }
    }

    /// The `embala-nupkg` spec for this section, with `src` and script paths
    /// resolved against `base` (the config file's directory). Expects a
    /// validated config.
    pub fn spec(&self, package: &Package, base: &Path) -> Result<embala_nupkg::NupkgSpec> {
        let files = || {
            self.files
                .iter()
                .map(|f| embala_nupkg::FileSpec {
                    src: base.join(&f.src),
                    dest: f.dest.clone(),
                    shim: f.shim.unwrap_or(true),
                })
                .collect()
        };
        let scripts = self.scripts.as_ref().map(|scripts| match scripts {
            NupkgScripts::Generate => embala_nupkg::Scripts::Generate,
            NupkgScripts::Supplied(table) => embala_nupkg::Scripts::Supplied {
                install: base.join(
                    table
                        .install
                        .as_ref()
                        .expect("config validation requires install"),
                ),
                uninstall: table.uninstall.as_ref().map(|p| base.join(p)),
                before_modify: table.before_modify.as_ref().map(|p| base.join(p)),
            },
        });
        let style = match self.style {
            NupkgStyle::Embedded => embala_nupkg::Style::Embedded {
                files: files(),
                scripts,
            },
            NupkgStyle::Plain => embala_nupkg::Style::Plain {
                files: files(),
                scripts: scripts.expect("config validation requires scripts with style plain"),
            },
            NupkgStyle::Download => {
                // For download style the files list names the downloaded
                // payload's dest; one URL downloads one file.
                let [file] = self.files.as_slice() else {
                    bail!(
                        "nupkg: style \"download\" needs exactly one files entry (its dest \
                         names the downloaded payload), got {}",
                        self.files.len()
                    );
                };
                embala_nupkg::Style::Download {
                    url: self.url.clone().expect("config validation requires url"),
                    checksum: self
                        .checksum
                        .clone()
                        .expect("config validation requires checksum"),
                    dest: file.dest.clone(),
                }
            }
        };
        Ok(embala_nupkg::NupkgSpec {
            name: package.name.clone(),
            display_name: package.display_name.clone(),
            version: package.version.clone(),
            identifier: package.identifier.clone(),
            publisher: package.publisher.clone(),
            description: package.description.clone(),
            homepage: package.homepage.clone(),
            license: package.license.clone(),
            copyright: package.copyright.clone(),
            tags: package.tags.clone().unwrap_or_default(),
            release_notes: self.release_notes.clone(),
            require_license_acceptance: package.require_license_acceptance,
            project_source_url: self.project_source_url.clone(),
            package_source_url: self.package_source_url.clone(),
            license_url: self.license_url.clone(),
            icon: package.icon.as_ref().map(|p| base.join(p)),
            icon_url: self.icon_url.clone(),
            style,
        })
    }
}

/// Windows setup.exe selects the embedded stub by arch; only 64-bit targets
/// exist (unknown variants are rejected at parse time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, clap::ValueEnum)]
pub enum SetupArch {
    #[serde(rename = "x86_64")]
    #[value(name = "x86_64")]
    X86_64,
    #[serde(rename = "aarch64")]
    #[value(name = "aarch64")]
    Aarch64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum InstallMode {
    #[default]
    PerUser,
    PerMachine,
    UserChoice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ShortcutLocation {
    #[default]
    StartMenu,
    Desktop,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Component {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub files: Vec<FileEntry>,
}

/// A declarative uninstall option (spec R2): a labelled checkbox the uninstaller
/// confirm dialog shows, readable from `uninstall.lua` via `ui.selected(id)`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct UninstallOptionEntry {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub default: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Shortcut {
    pub name: String,
    /// Dest (relative to install dir) the shortcut targets.
    pub target: String,
    pub args: Option<String>,
    pub icon: Option<String>,
    #[serde(default)]
    pub location: ShortcutLocation,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SetupSection {
    pub arch: SetupArch,
    pub files: Vec<FileEntry>,
    /// Dest of the shortcut target + ARP DisplayIcon, relative to install dir.
    pub main_executable: Option<String>,
    /// Stub icon (PNG/ICO), relative to the config dir; falls back to
    /// `[package].icon` (the `[app]` convention) when unset (spec R7).
    pub icon: Option<PathBuf>,
    /// Wizard banner (BMP, magic `BM`), relative to the config dir, patched as
    /// the `EMBALA_BANNER` resource (spec R7).
    pub banner: Option<PathBuf>,
    #[serde(default)]
    pub install_mode: InstallMode,
    /// Path (relative to the config dir) to a license text file.
    pub license: Option<PathBuf>,
    #[serde(default)]
    pub components: Vec<Component>,
    #[serde(default)]
    pub shortcuts: Vec<Shortcut>,
    /// Declarative uninstall options (spec R2). Allowed with both declarative and
    /// raw-`script` configs (they concern uninstall, not install lowering).
    #[serde(default)]
    pub uninstall_options: Vec<UninstallOptionEntry>,
    /// Escape-hatch path to a raw `install.lua` (relative to the config dir).
    pub script: Option<PathBuf>,
    pub uninstall_script: Option<PathBuf>,
}

impl SetupSection {
    /// [`normalize_dest`] on file dests and the fields naming one.
    fn normalize(&mut self) -> Result<()> {
        let files = self
            .files
            .iter_mut()
            .chain(self.components.iter_mut().flat_map(|c| c.files.iter_mut()));
        normalize_file_dests("setup", files.map(|f| &mut f.dest))?;
        if let Some(main) = &mut self.main_executable {
            normalize_dest("setup", "main-executable", main)?;
        }
        for shortcut in &mut self.shortcuts {
            let field = format!("shortcut {:?} target", shortcut.name);
            normalize_dest("setup", &field, &mut shortcut.target)?;
        }
        Ok(())
    }

    /// Every dest a completed install would carry (top-level + component files).
    /// Used to check shortcut/main-executable targets resolve (spec R20).
    fn installed_dests(&self) -> Vec<&str> {
        self.files
            .iter()
            .chain(self.components.iter().flat_map(|c| c.files.iter()))
            .map(|f| f.dest.as_str())
            .collect()
    }

    /// Drop absent optional files and expand directory srcs into their
    /// files, top-level and per component, before lowering sees them.
    /// `main-executable` (shortcut, ARP DisplayIcon, finish-page run) and
    /// shortcut targets must name an installed file, not a dropped one. That
    /// check runs here rather than at load: a target inside a directory src
    /// only exists once the tree is expanded.
    pub fn drop_absent_optional(&mut self, base: &Path) -> Result<()> {
        let mut dropped = drop_absent("setup", &mut self.files, base)?;
        for component in &mut self.components {
            dropped.extend(drop_absent("setup", &mut component.files, base)?);
        }
        expand_dirs("setup", &mut self.files, base, FileEntry::tree_file)?;
        for component in &mut self.components {
            expand_dirs("setup", &mut component.files, base, FileEntry::tree_file)?;
        }
        let dests = self.installed_dests();
        ensure_unique_dests("setup", dests.iter().copied())?;
        let main = self
            .main_executable
            .as_deref()
            .map(|m| ("main-executable".to_string(), m));
        let targets = self
            .shortcuts
            .iter()
            .map(|s| (format!("shortcut {:?} target", s.name), s.target.as_str()));
        ensure_not_dropped("setup", &dropped, &dests, main.into_iter().chain(targets))?;
        if let Some(main) = &self.main_executable {
            if !dests.contains(&main.as_str()) {
                bail!(
                    "setup: main-executable {:?} is not among the installed file dests",
                    main
                );
            }
        }
        for shortcut in &self.shortcuts {
            if !dests.contains(&shortcut.target.as_str()) {
                bail!(
                    "setup: shortcut {:?} target {:?} is not among the installed file dests",
                    shortcut.name,
                    shortcut.target
                );
            }
        }
        Ok(())
    }
}

/// User-supplied signing commands (spec R5/R6). embala never implements a
/// signature format — it only shells out to `command` with `$f` = the
/// artifact's absolute path.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct SignSection {
    pub windows: Option<WindowsSign>,
    pub macos: Option<MacosSign>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct WindowsSign {
    pub command: String,
    /// Path (relative to the config dir) to a pre-signed bare uninstall stub;
    /// when set, embala embeds it instead of signing the embedded stub itself.
    pub signed_stub: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct MacosSign {
    pub command: String,
}

impl Config {
    /// `version` (the CLI's `--version`) replaces `[package].version` before
    /// validation, so an override gets the same version check as the file.
    pub fn load(path: &Path, version: Option<&str>) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let mut config: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if let Some(version) = version {
            config.package.version = version.to_string();
        }
        config.validate()?;
        Ok(config)
    }

    /// Normalizes msi/nupkg/setup dests (see [`normalize_dest`]) first, so
    /// every later check and builder sees one spelling.
    fn validate(&mut self) -> Result<()> {
        if let Some(msi) = &mut self.msi {
            msi.normalize()?;
        }
        if let Some(nupkg) = &mut self.nupkg {
            nupkg.normalize()?;
        }
        if let Some(setup) = &mut self.setup {
            setup.normalize()?;
        }
        let p = &self.package;
        if p.name.is_empty()
            || !p
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            bail!("package.name must match [a-z0-9-]+ (got {:?})", p.name);
        }
        // SemVer 2.0 only. Formats whose version fields are numeric (MSI
        // ProductVersion, VERSIONINFO) take the x.y.z core.
        if let Err(e) = semver::Version::parse(&p.version) {
            bail!(
                "package.version must be SemVer 2.0, e.g. 1.2.3, 1.2.3-beta.1 or \
                 1.2.3-dev.4+g1a2b3c (got {:?}): {e}",
                p.version
            );
        }
        if !is_reverse_dns(&p.identifier) {
            bail!(
                "package.identifier must be reverse-DNS-like, e.g. com.example.app (got {:?})",
                p.identifier
            );
        }
        // Tags are space-joined into the nuspec <tags> element, so whitespace
        // inside one tag would silently split it.
        for tag in p.tags.iter().flatten() {
            if tag.is_empty() || tag.chars().any(char::is_whitespace) {
                bail!(
                    "package.tags entries must be non-empty and contain no whitespace (got {:?})",
                    tag
                );
            }
        }
        if let Some(nupkg) = &self.nupkg {
            match nupkg.style {
                NupkgStyle::Download if nupkg.url.is_none() || nupkg.checksum.is_none() => {
                    bail!("nupkg: style \"download\" requires both url and checksum");
                }
                NupkgStyle::Embedded | NupkgStyle::Plain
                    if nupkg.url.is_some() || nupkg.checksum.is_some() =>
                {
                    bail!("nupkg: url/checksum are only valid with style \"download\"");
                }
                NupkgStyle::Download
                    if nupkg.scripts.is_some() || nupkg.files.iter().any(|f| f.shim.is_some()) =>
                {
                    bail!(
                        "nupkg: scripts and shim are not valid with style \"download\" \
                         (it writes its own install script)"
                    );
                }
                NupkgStyle::Plain if nupkg.scripts.is_none() => {
                    bail!(
                        "nupkg: style \"plain\" requires scripts (\"generate\" or a table with \
                         install): without them the package installs nothing"
                    );
                }
                NupkgStyle::Plain if nupkg.files.iter().any(|f| f.shim == Some(false)) => {
                    bail!(
                        "nupkg: shim = false has no effect with style \"plain\" (its guard \
                         fails a Chocolatey install before anything is shimmed)"
                    );
                }
                _ => {}
            }
            if let Some(NupkgScripts::Supplied(table)) = &nupkg.scripts {
                if table.install.is_none() {
                    bail!(
                        "nupkg: a scripts table requires install (uninstall and \
                         before-modify alone would never run at install)"
                    );
                }
            }
            if nupkg.style == NupkgStyle::Download && nupkg.files.iter().any(|f| f.optional) {
                bail!("nupkg: optional has no effect with style \"download\" (src is never read)");
            }
            if p.require_license_acceptance && nupkg.license_url.is_none() {
                bail!(
                    "package.require-license-acceptance = true requires nupkg.license-url \
                     (Chocolatey rejects the package otherwise)"
                );
            }
            // Layout rules (dests, script-name and .ignore collisions, the
            // display name generated scripts install under) belong to
            // embala-nupkg; run them now so a bad [nupkg] fails before any
            // format builds. No filesystem access.
            embala_nupkg::validate(&nupkg.spec(p, Path::new(""))?)?;
        }
        if let Some(setup) = &self.setup {
            validate_setup(setup)?;
        }
        if let Some(pkg) = &self.pkg {
            pkg.check_shape()?;
            // Layout rules (component names and identifiers, dest shape,
            // duplicates, file/directory and cross-component conflicts)
            // belong to embala-pkg; run them now so a bad [pkg] fails before
            // any format builds. No filesystem access.
            embala_pkg::validate(&pkg.spec(p, Path::new("")))?;
        }
        if let Some(sign) = &self.sign {
            // signed-stub existence is a build-time check (needs the config dir);
            // it lives in `build_setup`, mirroring `validate_setup_paths`.
            for (platform, command) in [
                ("windows", sign.windows.as_ref().map(|w| &w.command)),
                ("macos", sign.macos.as_ref().map(|m| &m.command)),
            ] {
                if let Some(command) = command {
                    if command.is_empty() || !command.contains("$f") {
                        bail!(
                            "sign.{platform}: command must be non-empty and contain $f (got {:?})",
                            command
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

/// Structural `[setup]` validation (spec R20), no filesystem access. The `src`-
/// existence and `license`-path checks need the config-dir base and so live in
/// `build_setup` (`main.rs`), which resolves it.
fn validate_setup(setup: &SetupSection) -> Result<()> {
    // A raw script owns install behavior; the declarative sugar it would
    // conflict with must not also be present (surface it, don't silently drop).
    if setup.script.is_some()
        && (!setup.components.is_empty()
            || !setup.shortcuts.is_empty()
            || setup.main_executable.is_some())
    {
        bail!(
            "setup: `script` cannot be combined with `components`, `shortcuts`, or \
             `main-executable` — the raw script owns that behavior"
        );
    }
    let mut ids = std::collections::BTreeSet::new();
    for component in &setup.components {
        if !ids.insert(component.id.as_str()) {
            bail!("setup: duplicate component id {:?}", component.id);
        }
    }
    // Uninstall options: non-empty unique ids, non-empty labels (spec R2). The
    // ids reach `ui.selected(id)` at uninstall, so a blank/dup id is a hard error.
    let mut opt_ids = std::collections::BTreeSet::new();
    for option in &setup.uninstall_options {
        if option.id.is_empty() {
            bail!("setup: uninstall-option id must be non-empty");
        }
        if option.label.is_empty() {
            bail!(
                "setup: uninstall-option {:?} label must be non-empty",
                option.id
            );
        }
        if !opt_ids.insert(option.id.as_str()) {
            bail!("setup: duplicate uninstall-option id {:?}", option.id);
        }
    }
    // main-executable and shortcut targets are checked against the installed
    // dests in `drop_absent_optional`, once directory srcs are expanded.
    Ok(())
}

/// Filesystem `[setup]` validation (spec R20): every `src` and the optional
/// `license`/`script` paths must exist, resolved relative to `base` (the config
/// file's directory). Called from `build_setup`, which knows `base`.
pub fn validate_setup_paths(setup: &SetupSection, base: &Path) -> Result<()> {
    let srcs = setup
        .files
        .iter()
        .chain(setup.components.iter().flat_map(|c| c.files.iter()))
        .map(|f| &f.src);
    for src in srcs {
        let resolved = base.join(src);
        if !resolved.exists() {
            bail!("setup: payload src {} does not exist", resolved.display());
        }
    }
    for (field, path) in [
        ("license", &setup.license),
        ("script", &setup.script),
        ("uninstall-script", &setup.uninstall_script),
        ("icon", &setup.icon),
        ("banner", &setup.banner),
    ] {
        if let Some(path) = path {
            let resolved = base.join(path);
            if !resolved.exists() {
                bail!("setup: {field} path {} does not exist", resolved.display());
            }
        }
    }
    // The banner is patched as a raw bitmap resource, so reject anything that is
    // not a BMP up front rather than shipping a broken wizard (spec R7).
    if let Some(banner) = &setup.banner {
        let resolved = base.join(banner);
        let head = std::fs::read(&resolved)?;
        if !head.starts_with(b"BM") {
            bail!(
                "setup: banner {} must be a BMP (magic \"BM\")",
                resolved.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_toml() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/hello/embala.toml"
        ))
        .expect("fixture config")
    }

    fn parse(text: &str) -> Result<Config> {
        let mut config: Config = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    #[test]
    fn fixture_config_parses_with_all_sections() {
        let config = parse(&fixture_toml()).expect("fixture must be valid");
        assert_eq!(config.package.name, "hello");
        assert_eq!(config.package.identifier, "ca.hrndz.embala.hello");
        assert!(config.msi.is_some());
        assert!(config.app.is_some());
        assert!(config.pkg.is_some());
        assert!(config.nupkg.is_some());
        assert!(config.setup.is_some());
        // Phase 4: the fixture carries the nupkg metadata end-to-end. Keep the
        // [package].icon fallback path exercised — the fixture no longer sets
        // [app].icon, so the .app builder must fall back to [package].icon.
        assert_eq!(
            config.package.copyright.as_deref(),
            Some("© 2026 Carlos Hernandez")
        );
        assert_eq!(
            config.package.tags.as_deref(),
            Some(&["cli".to_string(), "embala".to_string(), "demo".to_string()][..])
        );
        assert_eq!(config.package.icon.as_deref(), Some(Path::new("icon.png")));
        // require-license-acceptance stays unset so the choco-install gate is
        // acceptance-prompt-free.
        assert!(!config.package.require_license_acceptance);
        assert!(config.app.as_ref().unwrap().icon.is_none());
        let nupkg = config.nupkg.as_ref().unwrap();
        assert_eq!(
            nupkg.license_url.as_deref(),
            Some("https://github.com/hurricanehrndz/embala/blob/main/LICENSE")
        );
        assert_eq!(
            nupkg.icon_url.as_deref(),
            Some("https://github.com/hurricanehrndz/embala/raw/main/fixtures/hello/icon.png")
        );
        let msi = config.msi.unwrap();
        assert_eq!(msi.arch, MsiArch::X86_64);
        // Disabled, so installing the (non-service) fixture exe never tries
        // to start it.
        let service = msi.service.unwrap();
        assert_eq!(service.name, "embala-hello");
        assert_eq!(service.start, ServiceStart::Disabled);
        assert!(msi.add_to_path);
        assert_eq!(msi.registry.len(), 2);
        assert_eq!(msi.registry[0].root, RegistryRoot::Hklm);
        assert_eq!(msi.registry[0].name.as_deref(), Some("InstallDir"));
        assert_eq!(
            msi.registry[0].value,
            RegistryData::String("[INSTALLDIR]".to_string())
        );
        assert_eq!(msi.registry[1].value, RegistryData::Integer(1));
        assert_eq!(
            config.pkg.unwrap().scripts.as_deref(),
            Some(Path::new("scripts"))
        );
        let setup = config.setup.unwrap();
        assert_eq!(setup.arch, SetupArch::X86_64);
        // install-mode defaults to per-user when omitted (spec R18).
        assert_eq!(setup.install_mode, InstallMode::PerUser);
        // The fixture drives the declarative (lowered) path, not the raw-script
        // escape hatch: main-executable + license + a component, no `script`.
        assert_eq!(setup.main_executable.as_deref(), Some("hello.exe"));
        assert_eq!(setup.license.as_deref(), Some(Path::new("license.txt")));
        assert!(setup.script.is_none());
        assert_eq!(setup.components.len(), 1);
        assert_eq!(setup.components[0].id, "docs");
        assert!(setup.components[0].default);
        assert_eq!(setup.components[0].files[0].dest, "readme.txt");
    }

    #[test]
    fn msi_registry_accepts_only_hklm() {
        // Why: the MSI is per-machine and often installed as SYSTEM, where
        // HKCU is SYSTEM's hive, so a user-hive value would land nowhere
        // useful. Anything but HKLM must fail at parse time, naming HKLM.
        for root in ["HKCU", "HKCR", "hklm"] {
            let text = fixture_toml().replace("root = \"HKLM\"", &format!("root = \"{root}\""));
            let err = format!("{:#}", parse(&text).unwrap_err());
            assert!(err.contains("expected `HKLM`"), "{root}: {err}");
        }
        // REG_DWORD is a 32-bit signed MSI integer.
        let text = fixture_toml().replace("value = 1 }", "value = 4294967296 }");
        assert!(parse(&text).is_err());
    }

    /// The fixture with its Phase-4 metadata keys stripped, so the mutation
    /// tests below can splice their own variants without colliding
    /// (duplicate-key) with the metadata the fixture now carries end-to-end.
    fn fixture_toml_without_metadata() -> String {
        const STRIPPED: &[&str] = &[
            "copyright =",
            "tags =",
            "icon =",
            "project-source-url =",
            "package-source-url =",
            "release-notes =",
            "icon-url =",
            "license-url =",
        ];
        fixture_toml()
            .lines()
            .filter(|line| {
                let key = line.trim_start();
                !STRIPPED.iter().any(|prefix| key.starts_with(prefix))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Splice extra keys into the fixture's `[package]` table (after
    /// `license`) and its `[nupkg]` table (after `style`).
    fn with_metadata(package_keys: &str, nupkg_keys: &str) -> String {
        fixture_toml_without_metadata()
            .replace(
                "license = \"MIT\"",
                &format!("license = \"MIT\"\n{package_keys}"),
            )
            .replace(
                "style = \"embedded\"",
                &format!("style = \"embedded\"\n{nupkg_keys}"),
            )
    }

    #[test]
    fn new_metadata_keys_parse() {
        let config = parse(&with_metadata(
            "copyright = \"© 2026 Carlos Hernandez\"\n\
             tags = [\"cli\", \"demo\"]\n\
             icon = \"icon.png\"\n\
             require-license-acceptance = true",
            "project-source-url = \"https://github.com/hurricanehrndz/embala\"\n\
             package-source-url = \"https://github.com/hurricanehrndz/embala-packages\"\n\
             release-notes = \"First release.\"\n\
             icon-url = \"https://example.com/icon.png\"\n\
             license-url = \"https://example.com/LICENSE\"",
        ))
        .expect("new metadata keys must parse");
        let p = &config.package;
        assert_eq!(p.copyright.as_deref(), Some("© 2026 Carlos Hernandez"));
        assert_eq!(
            p.tags.as_deref(),
            Some(&["cli".to_string(), "demo".to_string()][..])
        );
        assert_eq!(p.icon.as_deref(), Some(Path::new("icon.png")));
        assert!(p.require_license_acceptance);
        let n = config.nupkg.unwrap();
        assert_eq!(
            n.project_source_url.as_deref(),
            Some("https://github.com/hurricanehrndz/embala")
        );
        assert_eq!(
            n.package_source_url.as_deref(),
            Some("https://github.com/hurricanehrndz/embala-packages")
        );
        assert_eq!(n.release_notes.as_deref(), Some("First release."));
        assert_eq!(n.icon_url.as_deref(), Some("https://example.com/icon.png"));
        assert_eq!(
            n.license_url.as_deref(),
            Some("https://example.com/LICENSE")
        );
    }

    #[test]
    fn require_license_acceptance_needs_a_license_url() {
        let err = parse(&with_metadata("require-license-acceptance = true", ""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("requires nupkg.license-url"), "{err}");
        parse(&with_metadata(
            "require-license-acceptance = true",
            "license-url = \"https://example.com/LICENSE\"",
        ))
        .expect("license-url satisfies the coupling rule");
    }

    #[test]
    fn whitespace_in_a_tag_is_rejected() {
        let err = parse(&with_metadata("tags = [\"cli tool\"]", ""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("no whitespace"), "{err}");
    }

    #[test]
    fn version_is_semver_2_only() {
        // Why: alpha, beta and dev builds need prerelease and build metadata,
        // and the old four-part x.y.z.build form is not SemVer.
        let with =
            |v: &str| fixture_toml().replace("version = \"0.1.0\"", &format!("version = \"{v}\""));
        for good in ["0.1.0-beta.1", "0.1.0-dev.4+g1a2b3c", "0.1.0+42"] {
            assert_eq!(parse(&with(good)).unwrap().package.version, good);
        }
        for bad in ["0.1.0.42", "0.1", "01.1.0", "0.1.0-", "0.1.0-beta..1"] {
            let err = parse(&with(bad)).unwrap_err().to_string();
            assert!(err.contains("SemVer 2.0"), "{bad}: {err}");
        }
    }

    #[test]
    fn unknown_key_is_rejected() {
        let text = format!("{}\n[msi2]\narch = \"x86_64\"\n", fixture_toml());
        assert!(parse(&text).is_err());
    }

    #[test]
    fn thirty_two_bit_arch_is_rejected() {
        let text = fixture_toml().replace("arch = \"x86_64\"", "arch = \"x86\"");
        assert!(parse(&text).is_err());
    }

    #[test]
    fn unknown_service_start_is_rejected() {
        // Why: the start type maps onto a fixed SCM enum; a typo must not
        // silently become some default.
        let text = fixture_toml().replace("start = \"disabled\"", "start = \"boot\"");
        assert!(parse(&text).is_err());
        let text = fixture_toml().replace("start = \"disabled\"", "start = \"auto\"");
        let service = parse(&text).unwrap().msi.unwrap().service.unwrap();
        assert_eq!(service.start, ServiceStart::Auto);
    }

    #[test]
    fn download_style_requires_url_and_checksum() {
        let text = fixture_toml().replace("style = \"embedded\"", "style = \"download\"");
        let err = parse(&text).unwrap_err().to_string();
        assert!(
            err.contains("requires both url and checksum"),
            "unexpected error: {err}"
        );
    }

    /// A `[setup]` block with the full R18 surface for the validation tests.
    const SETUP_FULL: &str = r#"
[setup]
arch = "x86_64"
main-executable = "hello.exe"
install-mode = "user-choice"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
components = [{ id = "core", label = "Core", default = true, files = [{ src = "dist/hello.exe", dest = "extra.exe" }] }]
shortcuts = [{ name = "Hello", target = "hello.exe", location = "desktop" }]
"#;

    fn with_setup(block: &str) -> String {
        // Drop the fixture's own [setup] section, then append the test block.
        let base = fixture_toml();
        let cut = base.find("\n[setup]").unwrap_or(base.len());
        format!("{}{}", &base[..cut], block)
    }

    #[test]
    fn full_setup_section_parses() {
        let config = parse(&with_setup(SETUP_FULL)).expect("full setup section must be valid");
        let setup = config.setup.unwrap();
        assert_eq!(setup.install_mode, InstallMode::UserChoice);
        assert_eq!(setup.components.len(), 1);
        assert_eq!(setup.shortcuts[0].location, ShortcutLocation::Desktop);
    }

    #[test]
    fn unknown_setup_arch_is_rejected() {
        let text = with_setup(SETUP_FULL).replace("arch = \"x86_64\"", "arch = \"x86\"");
        assert!(parse(&text).is_err());
    }

    #[test]
    fn main_executable_not_in_dests_is_rejected() {
        // Checked once directory srcs are expanded, which needs the config
        // dir, so the error comes from `drop_absent_optional`, not `load`.
        let dir = optional_dir("setup-dests");
        for (from, to, needle) in [
            (
                "main-executable = \"hello.exe\"",
                "main-executable = \"nope.exe\"",
                "setup: main-executable \"nope.exe\" is not among the installed file dests",
            ),
            (
                "target = \"hello.exe\"",
                "target = \"nope.exe\"",
                "setup: shortcut \"Hello\" target \"nope.exe\" is not among the installed file dests",
            ),
        ] {
            let mut config = parse(&with_setup(SETUP_FULL).replace(from, to)).unwrap();
            let setup = config.setup.as_mut().unwrap();
            let err = setup.drop_absent_optional(&dir).unwrap_err().to_string();
            assert!(err.contains(needle), "{err}");
        }
    }

    #[test]
    fn duplicate_component_ids_are_rejected() {
        let block = r#"
[setup]
arch = "x86_64"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
components = [
  { id = "core", label = "A" },
  { id = "core", label = "B" },
]
"#;
        let err = parse(&with_setup(block)).unwrap_err().to_string();
        assert!(err.contains("duplicate component id"), "{err}");
    }

    #[test]
    fn uninstall_options_parse() {
        let block = r#"
[setup]
arch = "x86_64"
main-executable = "hello.exe"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
uninstall-options = [
  { id = "purge-data", label = "Delete all data", default = false },
  { id = "keep-logs", label = "Keep logs" },
]
"#;
        let config = parse(&with_setup(block)).expect("uninstall-options must parse");
        let setup = config.setup.unwrap();
        assert_eq!(setup.uninstall_options.len(), 2);
        assert_eq!(setup.uninstall_options[0].id, "purge-data");
        assert!(!setup.uninstall_options[0].default);
        assert_eq!(setup.uninstall_options[1].label, "Keep logs");
    }

    #[test]
    fn duplicate_uninstall_option_ids_are_rejected() {
        let block = r#"
[setup]
arch = "x86_64"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
uninstall-options = [
  { id = "purge-data", label = "A" },
  { id = "purge-data", label = "B" },
]
"#;
        let err = parse(&with_setup(block)).unwrap_err().to_string();
        assert!(err.contains("duplicate uninstall-option id"), "{err}");
    }

    #[test]
    fn empty_uninstall_option_id_or_label_is_rejected() {
        let empty_id = r#"
[setup]
arch = "x86_64"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
uninstall-options = [{ id = "", label = "A" }]
"#;
        assert!(
            parse(&with_setup(empty_id))
                .unwrap_err()
                .to_string()
                .contains("id must be non-empty")
        );
        let empty_label = r#"
[setup]
arch = "x86_64"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
uninstall-options = [{ id = "purge-data", label = "" }]
"#;
        assert!(
            parse(&with_setup(empty_label))
                .unwrap_err()
                .to_string()
                .contains("label must be non-empty")
        );
    }

    #[test]
    fn banner_without_bm_magic_is_rejected() {
        // Why: the banner is patched into the stub as a raw bitmap resource, so a
        // non-BMP would ship a broken wizard; reject it at validation (spec R7).
        let dir = std::env::temp_dir().join("embala-banner-magic-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(dir.join("dist/hello.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("bad.bmp"), b"NOTBMP").unwrap();
        std::fs::write(dir.join("good.bmp"), b"BM and pixels").unwrap();

        let block = r#"
[setup]
arch = "x86_64"
banner = "bad.bmp"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
"#;
        let config: Config = toml::from_str(&with_setup(block)).unwrap();
        let err = validate_setup_paths(config.setup.as_ref().unwrap(), &dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("must be a BMP"), "{err}");

        let good = with_setup(block).replace("bad.bmp", "good.bmp");
        let config: Config = toml::from_str(&good).unwrap();
        validate_setup_paths(config.setup.as_ref().unwrap(), &dir).expect("BM magic accepted");
    }

    #[test]
    fn script_with_sugar_is_rejected() {
        let block = r#"
[setup]
arch = "x86_64"
script = "install.lua"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
shortcuts = [{ name = "Hello", target = "hello.exe" }]
"#;
        let err = parse(&with_setup(block)).unwrap_err().to_string();
        assert!(err.contains("cannot be combined with"), "{err}");
    }

    /// The fixture with its `[pkg]` files line swapped for `files`, plus
    /// any extra `[pkg]` keys.
    fn with_pkg(files: &str, extra: &str) -> String {
        fixture_toml().replace(
            "files = [{ src = \"hello.sh\", dest = \"bin/embala-hello\" }]",
            &format!("files = {files}\n{extra}"),
        )
    }

    #[test]
    fn pkg_modes_and_directories_parse() {
        let text = with_pkg(
            r#"[{ src = "hello.sh", dest = "etc/credentials", mode = 0o600 }, { src = "hello.sh", dest = "bin/embala-hello" }]"#,
            r#"directories = [{ dest = "keys", mode = 0o700 }, { dest = "empty" }]"#,
        );
        let pkg = parse(&text).expect("pkg modes must parse").pkg.unwrap();
        assert_eq!(pkg.files[0].mode, Some(0o600));
        assert_eq!(
            pkg.files[1].mode, None,
            "absent mode keeps the exec-bit rule"
        );
        assert_eq!(pkg.directories[0].dest, "keys");
        assert_eq!(pkg.directories[0].mode, Some(0o700));
        assert_eq!(pkg.directories[1].mode, None);
    }

    #[test]
    fn pkg_mode_beyond_permission_bits_is_rejected() {
        // Why: setuid/setgid/sticky would grant privilege on install; they are
        // not supported, so they must fail loudly rather than be masked.
        for mode in ["0o4755", "0o2755", "0o1777"] {
            let file = with_pkg(
                &format!(r#"[{{ src = "hello.sh", dest = "bin/embala-hello", mode = {mode} }}]"#),
                "",
            );
            let err = format!("{:#}", parse(&file).unwrap_err());
            assert!(err.contains("permission bits only"), "{mode}: {err}");
            let dir = with_pkg(
                r#"[{ src = "hello.sh", dest = "bin/embala-hello" }]"#,
                &format!(r#"directories = [{{ dest = "keys", mode = {mode} }}]"#),
            );
            assert!(parse(&dir).is_err(), "directory {mode}");
        }
    }

    #[test]
    fn mode_outside_pkg_fails_to_parse() {
        // Why: only .pkg can honor a mode; elsewhere it must not be silently
        // dropped.
        let msi = fixture_toml().replace(
            "files = [{ src = \"dist/hello.exe\", dest = \"hello.exe\" }]\n# Registers",
            "files = [{ src = \"dist/hello.exe\", dest = \"hello.exe\", mode = 0o600 }]\n# Registers",
        );
        assert_ne!(msi, fixture_toml(), "replacement must hit [msi] files");
        let err = format!("{:#}", parse(&msi).unwrap_err());
        assert!(err.contains("unknown field `mode`"), "{err}");
    }

    #[test]
    fn pkg_directory_conflicts_are_rejected() {
        let files = r#"[{ src = "hello.sh", dest = "bin/embala-hello" }]"#;
        for (directories, needle) in [
            (
                r#"[{ dest = "keys" }, { dest = "keys" }]"#,
                "share the dest",
            ),
            (r#"[{ dest = "bin/embala-hello" }]"#, "share the dest"),
            (
                r#"[{ dest = "bin/embala-hello/keys" }]"#,
                "both a file and a directory",
            ),
            (r#"[{ dest = "../keys" }]"#, "relative"),
        ] {
            let text = with_pkg(files, &format!("directories = {directories}"));
            let err = format!("{:#}", parse(&text).unwrap_err());
            assert!(err.contains(needle), "{directories}: {err}");
        }
    }

    /// The fixture with its `[pkg]` section replaced by `block`.
    fn with_pkg_section(block: &str) -> String {
        let base = fixture_toml();
        let start = base.find("\n[pkg]").unwrap();
        let end = base.find("\n[nupkg]").unwrap();
        format!("{}\n{block}\n{}", &base[..start], &base[end..])
    }

    const APP_AND_DAEMON: &str = r#"[pkg]
enable-user-home = true

[[pkg.component]]
name = "app"
install-location = "/Applications"
files = [{ src = "dist/foo", dest = "Foo.app/Contents/MacOS/foo" }]

[[pkg.component]]
name = "daemon"
identifier = "ca.example.foo.daemon"
install-location = "/Library/LaunchDaemons"
files = [{ src = "launchd/foo.plist", dest = "foo.plist", mode = 0o644 }]
scripts = "pkg-scripts/daemon"
"#;

    #[test]
    fn flat_pkg_is_one_component_named_after_the_package() {
        // Existing configs must keep their receipt id and `<name>.pkg`, or
        // upgrades would leave the old receipt behind.
        let config = parse(&fixture_toml()).unwrap();
        let spec = config.pkg.unwrap().spec(&config.package, Path::new("cfg"));
        assert_eq!(spec.display_name, "Embala Hello");
        assert!(spec.enable_user_home);
        let [only] = spec.components.as_slice() else {
            panic!("one implicit component");
        };
        assert_eq!(only.name, "hello");
        assert_eq!(only.identifier, "ca.hrndz.embala.hello");
        assert_eq!(only.install_location, "/usr/local");
        assert_eq!(only.scripts.as_deref(), Some(Path::new("cfg/scripts")));
    }

    #[test]
    fn pkg_components_resolve_in_order() {
        let config = parse(&with_pkg_section(APP_AND_DAEMON)).unwrap();
        let spec = config.pkg.unwrap().spec(&config.package, Path::new("cfg"));
        assert!(spec.enable_user_home, "product-level");
        let summary: Vec<_> = spec
            .components
            .iter()
            .map(|c| {
                (
                    c.name.as_str(),
                    c.identifier.as_str(),
                    c.install_location.as_str(),
                    c.version.as_str(),
                )
            })
            .collect();
        // Config order is install order; the identifier defaults to
        // <package.identifier>.<name> and an override keeps old receipts.
        assert_eq!(
            summary,
            [
                ("app", "ca.hrndz.embala.hello.app", "/Applications", "0.1.0"),
                (
                    "daemon",
                    "ca.example.foo.daemon",
                    "/Library/LaunchDaemons",
                    "0.1.0"
                ),
            ]
        );
        let daemon = &spec.components[1];
        assert_eq!(daemon.files[0].src, Path::new("cfg/launchd/foo.plist"));
        assert_eq!(daemon.files[0].mode, Some(0o644));
        assert_eq!(
            daemon.scripts.as_deref(),
            Some(Path::new("cfg/pkg-scripts/daemon"))
        );
    }

    #[test]
    fn bad_pkg_component_configs_are_rejected() {
        let component = |name: &str, extra: &str| {
            format!(
                "[[pkg.component]]\nname = \"{name}\"\ninstall-location = \"/opt/{name}\"\n\
                 files = [{{ src = \"hello.sh\", dest = \"x\" }}]\n{extra}\n"
            )
        };
        let two = |a: String, b: String| format!("[pkg]\n{a}{b}");
        for (block, needle) in [
            // Which keys belong to which component would be a guess.
            (
                format!(
                    "[pkg]\ninstall-location = \"/usr/local\"\n{}",
                    component("a", "")
                ),
                "not both",
            ),
            (
                format!("[pkg]\nscripts = \"scripts\"\n{}", component("a", "")),
                "not both",
            ),
            ("[pkg]\nenable-user-home = true".to_string(), "needs files"),
            (
                "[pkg]\nfiles = [{ src = \"hello.sh\", dest = \"x\" }]".to_string(),
                "install-location is required",
            ),
            (
                two(component("a", ""), component("a", "")),
                "two components are named",
            ),
            (
                two(
                    component("a", ""),
                    component("b", "identifier = \"ca.hrndz.embala.hello.a\""),
                ),
                "share the identifier",
            ),
            (
                format!("[pkg]\n{}", component("a b", "")),
                "component name \"a b\"",
            ),
            (
                format!("[pkg]\n{}", component("a", "identifier = \"nodots\"")),
                "identifier must be reverse-DNS-like",
            ),
            (
                two(
                    component("a", ""),
                    "[[pkg.component]]\nname = \"b\"\ninstall-location = \"/opt\"\n\
                     files = [{ src = \"hello.sh\", dest = \"a/x\" }]\n"
                        .to_string(),
                ),
                "both install \"/opt/a/x\"",
            ),
        ] {
            let err = format!("{:#}", parse(&with_pkg_section(&block)).unwrap_err());
            assert!(err.contains(needle), "{block}\n=> {err}");
        }
    }

    #[test]
    fn optional_files_drop_per_component() {
        let dir = optional_dir("pkg-components");
        let text = with_pkg_section(&format!(
            "[pkg]\n[[pkg.component]]\nname = \"a\"\ninstall-location = \"/opt\"\n\
             files = [{{ src = \"dist/hello.exe\", dest = \"hello.exe\" }}, {ABSENT}]\n"
        ));
        let mut config = parse(&text).unwrap();
        let pkg = config.pkg.as_mut().unwrap();
        pkg.drop_absent_optional(&dir).unwrap();
        let dests: Vec<&str> = pkg.component[0]
            .files
            .iter()
            .map(|f| f.dest.as_str())
            .collect();
        assert_eq!(dests, ["hello.exe"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fresh per-test dir holding `dist/hello.exe`, the only payload present.
    fn optional_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("embala-optional-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(dir.join("dist/hello.exe"), b"MZ").unwrap();
        dir
    }

    const ABSENT: &str = r#"{ src = "absent.exe", dest = "agent.exe", optional = true }"#;

    #[test]
    fn optional_parses_on_every_file_entry_and_defaults_off() {
        let text = fixture_toml()
            .replace(
                r#"files = [{ src = "hello.sh", dest = "bin/embala-hello" }]"#,
                r#"files = [{ src = "hello.sh", dest = "bin/embala-hello", mode = 0o600, optional = true }]"#,
            )
            .replace(
                r#"{ src = "readme.txt", dest = "readme.txt" }"#,
                r#"{ src = "readme.txt", dest = "readme.txt", optional = true }"#,
            );
        let config = parse(&text).expect("optional must parse");
        let pkg = &config.pkg.as_ref().unwrap().files[0];
        assert!(pkg.optional);
        assert_eq!(pkg.mode, Some(0o600));
        let setup = config.setup.as_ref().unwrap();
        assert!(setup.components[0].files[0].optional);
        assert!(!setup.files[0].optional, "optional defaults to false");
    }

    #[test]
    fn optional_with_download_style_is_rejected() {
        // Why: download style never reads src, so optional could only ever
        // change the build by removing the one entry the URL needs.
        let text = fixture_toml()
            .replace(
                "style = \"embedded\"",
                "style = \"download\"\nurl = \"https://e.x/a.exe\"\nchecksum = \"00\"",
            )
            .replace(
                r#"files = [{ src = "dist/hello.exe", dest = "hello.exe" }]

[setup]"#,
                r#"files = [{ src = "dist/hello.exe", dest = "hello.exe", optional = true }]

[setup]"#,
            );
        let err = parse(&text).unwrap_err().to_string();
        assert!(err.contains("no effect with style \"download\""), "{err}");
    }

    #[test]
    fn absent_optional_files_are_dropped_and_others_kept() {
        let dir = optional_dir("drop");
        let mut setup: SetupSection = toml::from_str(&format!(
            r#"arch = "x86_64"
main-executable = "hello.exe"
files = [{{ src = "dist/hello.exe", dest = "hello.exe", optional = true }}, {ABSENT}]
components = [{{ id = "extra", label = "Extra", files = [{ABSENT}] }}]"#
        ))
        .unwrap();
        setup.drop_absent_optional(&dir).unwrap();
        assert_eq!(setup.installed_dests(), ["hello.exe"]);
        assert!(setup.components[0].files.is_empty());
    }

    #[test]
    fn references_to_a_dropped_optional_file_are_rejected() {
        // Why: a shortcut, ARP icon, MSI entry point or service pointing at a
        // file the package does not ship is a broken install, not a skip.
        let dir = optional_dir("refs");
        let hello = r#"{ src = "dist/hello.exe", dest = "hello.exe" }"#;
        for (field, setup) in [
            (
                "main-executable",
                format!(
                    "arch = \"x86_64\"\nmain-executable = \"agent.exe\"\nfiles = [{hello}, {ABSENT}]"
                ),
            ),
            (
                "shortcut \"Agent\" target",
                format!(
                    "arch = \"x86_64\"\nfiles = [{hello}]\n\
                     components = [{{ id = \"a\", label = \"A\", files = [{ABSENT}] }}]\n\
                     shortcuts = [{{ name = \"Agent\", target = \"agent.exe\" }}]"
                ),
            ),
        ] {
            let mut setup: SetupSection = toml::from_str(&setup).unwrap();
            let err = setup.drop_absent_optional(&dir).unwrap_err().to_string();
            assert!(
                err.contains(&format!("setup: {field} \"agent.exe\"")),
                "{err}"
            );
            assert!(err.contains("optional file that was absent"), "{err}");
        }
        for (field, msi) in [
            ("main-executable", "main-executable = \"agent.exe\""),
            (
                "service executable",
                "main-executable = \"hello.exe\"\n\
                 service = { name = \"a\", start = \"auto\", executable = \"agent.exe\" }",
            ),
        ] {
            let mut msi: MsiSection = toml::from_str(&format!(
                "arch = \"x86_64\"\n{msi}\nfiles = [{hello}, {ABSENT}]"
            ))
            .unwrap();
            let err = msi.drop_absent_optional(&dir).unwrap_err().to_string();
            assert!(
                err.contains(&format!("msi: {field} \"agent.exe\"")),
                "{err}"
            );
        }
    }

    #[test]
    fn a_reference_another_entry_still_provides_is_kept() {
        let dir = optional_dir("shared-dest");
        let mut msi: MsiSection = toml::from_str(
            r#"arch = "x86_64"
main-executable = "hello.exe"
files = [{ src = "absent.exe", dest = "hello.exe", optional = true }, { src = "dist/hello.exe", dest = "hello.exe" }]"#,
        )
        .unwrap();
        msi.drop_absent_optional(&dir).unwrap();
        assert_eq!(msi.files.len(), 1);
    }

    #[test]
    fn only_not_found_counts_as_absent() {
        let dir = optional_dir("probe");
        assert!(optional_src_absent(&dir.join("missing")).unwrap());
        assert!(optional_src_absent(&dir.join("no/such/dir/file")).unwrap());
        assert!(!optional_src_absent(&dir.join("dist/hello.exe")).unwrap());
        assert!(!optional_src_absent(&dir.join("dist")).unwrap());
        #[cfg(unix)]
        {
            let err = optional_src_absent(Path::new("/dev/null")).unwrap_err();
            assert!(err.to_string().contains("not a regular file"), "{err}");
        }
    }

    #[test]
    fn a_present_optional_directory_is_kept_and_expanded() {
        // Why: every format installs a directory src as a tree, so an
        // optional one that exists must ship.
        let dir = optional_dir("pkg-dir");
        let mut pkg: PkgSection = toml::from_str(
            r#"install-location = "/usr/local"
files = [{ src = "dist", dest = "lib/hello", optional = true }]"#,
        )
        .unwrap();
        pkg.drop_absent_optional(&dir).unwrap();
        assert_eq!(pkg.files.len(), 1);

        let mut msi: MsiSection = toml::from_str(
            r#"arch = "x86_64"
main-executable = "app/hello.exe"
files = [{ src = "dist", dest = "app", optional = true }]"#,
        )
        .unwrap();
        msi.drop_absent_optional(&dir).unwrap();
        assert_eq!(msi_dests(&msi), ["app/hello.exe"]);
        assert!(!msi.files[0].optional, "a tree file is not optional");
    }

    fn msi_dests(msi: &MsiSection) -> Vec<&str> {
        msi.files.iter().map(|f| f.dest.as_str()).collect()
    }

    /// `optional_dir` plus a `tree/` src: `b.txt`, `a/z.dll`, `a/b/c.exe`
    /// and an empty `a/empty/`.
    fn tree_dir(name: &str) -> PathBuf {
        let dir = optional_dir(name);
        std::fs::create_dir_all(dir.join("tree/a/b")).unwrap();
        std::fs::create_dir_all(dir.join("tree/a/empty")).unwrap();
        std::fs::write(dir.join("tree/b.txt"), b"b").unwrap();
        std::fs::write(dir.join("tree/a/z.dll"), b"z").unwrap();
        std::fs::write(dir.join("tree/a/b/c.exe"), b"MZ").unwrap();
        dir
    }

    fn msi_with(files: &str) -> MsiSection {
        toml::from_str(&format!(
            "arch = \"x86_64\"\nmain-executable = \"hello.exe\"\nfiles = [{files}]"
        ))
        .unwrap()
    }

    #[test]
    fn directory_src_expands_to_sorted_slash_joined_dests() {
        let dir = tree_dir("expand");
        let hello = r#"{ src = "dist/hello.exe", dest = "hello.exe" }"#;
        let mut msi = msi_with(&format!(r#"{hello}, {{ src = "tree", dest = "lib/x" }}"#));
        msi.drop_absent_optional(&dir).unwrap();
        // The empty directory ships nothing; srcs stay config-relative.
        assert_eq!(
            msi_dests(&msi),
            [
                "hello.exe",
                "lib/x/a/b/c.exe",
                "lib/x/a/z.dll",
                "lib/x/b.txt"
            ]
        );
        assert_eq!(msi.files[1].src, Path::new("tree/a/b/c.exe"));

        let mut msi = msi_with(r#"{ src = "tree", dest = "." }, { src = "dist", dest = "." }"#);
        msi.drop_absent_optional(&dir).unwrap();
        assert_eq!(
            msi_dests(&msi),
            ["a/b/c.exe", "a/z.dll", "b.txt", "hello.exe"]
        );
    }

    #[test]
    fn bad_directory_srcs_are_rejected() {
        let dir = tree_dir("expand-errors");
        std::fs::create_dir_all(dir.join("hollow/empty")).unwrap();
        for (files, needle) in [
            (
                r#"{ src = "dist/hello.exe", dest = "." }"#,
                "msi: dest \".\" needs a directory src",
            ),
            (
                r#"{ src = "hollow", dest = "h" }, { src = "dist/hello.exe", dest = "hello.exe" }"#,
                "msi: directory src",
            ),
            (
                // An explicit entry colliding with a tree file.
                r#"{ src = "tree", dest = "." }, { src = "dist/hello.exe", dest = "b.txt" }"#,
                "msi: two files share the dest \"b.txt\"",
            ),
            (
                // Windows paths are case-insensitive.
                r#"{ src = "tree", dest = "." }, { src = "dist/hello.exe", dest = "A/Z.dll" }"#,
                "msi: two files share the dest \"A/Z.dll\"",
            ),
        ] {
            let err = msi_with(files)
                .drop_absent_optional(&dir)
                .unwrap_err()
                .to_string();
            assert!(err.contains(needle), "{files}: {err}");
        }
    }

    /// A loaded config holding just `section` (TOML, with its header).
    fn config_with(section: &str) -> Result<Config> {
        parse(&format!(
            "[package]\nname = \"hello\"\ndisplay-name = \"Hello\"\nversion = \"0.1.0\"\n\
             identifier = \"ca.hrndz.hello\"\npublisher = \"P\"\ndescription = \"D\"\n\n{section}"
        ))
    }

    #[test]
    fn dests_are_normalized_before_joining_and_comparing() {
        // Why: `bin/`, `./bin` and `bin` are one install path, and the setup
        // writer reads `\` as `/`; spelling must not change what installs or
        // let two files land on the same path.
        let dir = tree_dir("normalize");
        let mut config = config_with(
            r#"[setup]
arch = "x86_64"
main-executable = "bin/a/b/c.exe"
files = [{ src = "tree", dest = "./bin/" }, { src = "dist/hello.exe", dest = "x\\y//hello.exe" }]
shortcuts = [{ name = "Z", target = "bin/a/z.dll" }]"#,
        )
        .unwrap();
        let setup = config.setup.as_mut().unwrap();
        setup.drop_absent_optional(&dir).unwrap();
        assert_eq!(
            setup.installed_dests(),
            ["bin/a/b/c.exe", "bin/a/z.dll", "bin/b.txt", "x/y/hello.exe"]
        );
        let mut config = config_with(
            r#"[msi]
arch = "x86_64"
main-executable = "hello.exe"
files = [{ src = "tree", dest = "./" }, { src = "dist", dest = "./." }]"#,
        )
        .unwrap();
        let msi = config.msi.as_mut().unwrap();
        msi.drop_absent_optional(&dir).unwrap();
        assert_eq!(
            msi_dests(msi),
            ["a/b/c.exe", "a/z.dll", "b.txt", "hello.exe"]
        );

        let mut config = config_with(
            r#"[setup]
arch = "x86_64"
files = [{ src = "tree", dest = "." }, { src = "dist/hello.exe", dest = "A\\Z.dll" }]"#,
        )
        .unwrap();
        let setup = config.setup.as_mut().unwrap();
        let err = setup.drop_absent_optional(&dir).unwrap_err().to_string();
        assert!(
            err.contains("setup: two files share the dest \"A/Z.dll\""),
            "{err}"
        );
    }

    #[test]
    fn references_are_normalized_like_dests() {
        // Why: these configs built before directory srcs; normalizing only
        // the dests made their references stop matching.
        let dir = optional_dir("normalize-refs");
        let mut config = config_with(
            r#"[setup]
arch = "x86_64"
main-executable = "bin\\app.exe"
files = [{ src = "dist/hello.exe", dest = "bin\\app.exe" }]
shortcuts = [{ name = "App", target = "./bin/app.exe" }]"#,
        )
        .unwrap();
        let setup = config.setup.as_mut().unwrap();
        setup.drop_absent_optional(&dir).unwrap();
        // Lowering and the shortcut see the same spelling as the payload.
        assert_eq!(setup.main_executable.as_deref(), Some("bin/app.exe"));
        assert_eq!(setup.shortcuts[0].target, "bin/app.exe");

        let mut config = config_with(
            r#"[msi]
arch = "x86_64"
main-executable = "hello.exe"
files = [{ src = "dist", dest = "." }]
service = { name = "a", start = "auto", executable = "./hello.exe" }"#,
        )
        .unwrap();
        let msi = config.msi.as_mut().unwrap();
        msi.drop_absent_optional(&dir).unwrap();
        let service = msi.service.as_ref().unwrap();
        assert_eq!(service.executable.as_deref(), Some("hello.exe"));
    }

    #[test]
    fn nupkg_dests_are_normalized_before_load_validation() {
        // Why: msi and setup accept `bin/`; nupkg must not reject it at load.
        let config = config_with(
            r#"[nupkg]
style = "embedded"
files = [{ src = "dist/hello.exe", dest = "bin/" }]"#,
        )
        .unwrap();
        assert_eq!(config.nupkg.unwrap().files[0].dest, "bin");
    }

    #[test]
    fn empty_and_absolute_dests_are_rejected() {
        // Why: dropping a leading empty segment would turn `/bin/app.exe` or
        // a UNC path into a relative dest and build it; only "." is the root.
        let msi = "[msi]\narch = \"x86_64\"\nmain-executable = \"app.exe\"";
        let nupkg = "[nupkg]\nstyle = \"embedded\"";
        for (dest, needle) in [
            ("/bin/app.exe", r#"dest "/bin/app.exe" must be relative"#),
            (
                r"\\\\srv\\share\\app.exe",
                r#"dest "\\\\srv\\share\\app.exe" must be relative"#,
            ),
            (r"\\app.exe", r#"dest "\\app.exe" must be relative"#),
            ("", "dest must not be empty"),
        ] {
            for (section, head) in [("msi", msi), ("nupkg", nupkg)] {
                let files = format!("files = [{{ src = \"a\", dest = \"{dest}\" }}]");
                let err = config_with(&format!("{head}\n{files}"))
                    .unwrap_err()
                    .to_string();
                assert!(err.contains(&format!("{section}: {needle}")), "{err}");
            }
        }
        for (text, needle) in [
            (
                format!(
                    "{msi}\nfiles = [{{ src = \"a\", dest = \"app.exe\" }}]\n\
                     service = {{ name = \"a\", start = \"auto\", executable = \"/app.exe\" }}"
                ),
                r#"msi: service executable "/app.exe" must be relative"#,
            ),
            (
                "[setup]\narch = \"x86_64\"\nmain-executable = \"/app.exe\"\n\
                 files = [{ src = \"a\", dest = \"app.exe\" }]"
                    .to_string(),
                r#"setup: main-executable "/app.exe" must be relative"#,
            ),
        ] {
            let err = config_with(&text).unwrap_err().to_string();
            assert!(err.contains(needle), "{err}");
        }
        // `..` and drive letters survive normalization for the writers to
        // reject.
        for (raw, normalized) in [("a/../b", "a/../b"), ("C:\\x", "C:/x")] {
            let mut dest = raw.to_string();
            normalize_dest("msi", "dest", &mut dest).unwrap();
            assert_eq!(dest, normalized);
        }
    }

    #[test]
    fn a_dropped_optional_dest_is_compared_normalized() {
        let dir = optional_dir("dropped-normalized");
        let mut config = config_with(
            r#"[msi]
arch = "x86_64"
main-executable = "app/x.exe"
files = [{ src = "absent", dest = "./app/", optional = true }, { src = "dist/hello.exe", dest = "hello.exe" }]"#,
        )
        .unwrap();
        let err = config
            .msi
            .as_mut()
            .unwrap()
            .drop_absent_optional(&dir)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("msi: main-executable \"app/x.exe\" is an optional file that was absent"),
            "{err}"
        );
    }

    #[test]
    fn a_file_where_a_directory_is_needed_is_rejected() {
        // Why: Windows cannot create `a/z.dll` beside a file named `a`; the
        // build must fail, not the install.
        let dir = tree_dir("file-dir");
        let err =
            msi_with(r#"{ src = "tree", dest = "." }, { src = "dist/hello.exe", dest = "A" }"#)
                .drop_absent_optional(&dir)
                .unwrap_err()
                .to_string();
        assert!(
            err.contains("msi: dest \"A\" is a file, but \"a/b/c.exe\" needs it as a directory"),
            "{err}"
        );
    }

    #[test]
    fn a_missing_src_is_reported_before_its_dests_are_checked() {
        let dir = optional_dir("missing-src");
        for (dest, main) in [(".", "app.exe"), ("bin", "bin/app.exe")] {
            let mut setup: SetupSection = toml::from_str(&format!(
                "arch = \"x86_64\"\nmain-executable = \"{main}\"\n\
                 files = [{{ src = \"nope\", dest = \"{dest}\" }}]"
            ))
            .unwrap();
            let err = setup.drop_absent_optional(&dir).unwrap_err().to_string();
            assert!(
                err.contains(&format!(
                    "setup: payload src {} does not exist",
                    dir.join("nope").display()
                )),
                "{err}"
            );
        }
    }

    #[test]
    fn an_absent_optional_root_directory_is_only_a_possible_cause() {
        // Why: a dropped `dest = "."` could have held any file, so a typo'd
        // main-executable must not be blamed on it as a certainty.
        let dir = optional_dir("absent-root");
        let mut msi = msi_with(
            r#"{ src = "absent", dest = ".", optional = true }, { src = "dist/hello.exe", dest = "hello.exe" }"#,
        );
        msi.main_executable = "helo.exe".to_string();
        let err = msi.drop_absent_optional(&dir).unwrap_err().to_string();
        assert!(
            err.contains("msi: main-executable \"helo.exe\" is not installed; it may have been inside optional"),
            "{err}"
        );
        assert!(
            !err.contains("is an optional file that was absent"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn tree_symlinks_are_followed_to_files_only() {
        use std::os::unix::fs::symlink;
        let dir = tree_dir("expand-symlinks");
        symlink(dir.join("dist/hello.exe"), dir.join("tree/link.exe")).unwrap();
        let mut msi = msi_with(r#"{ src = "tree", dest = "." }"#);
        msi.drop_absent_optional(&dir).unwrap();
        assert!(
            msi_dests(&msi).contains(&"link.exe"),
            "{:?}",
            msi_dests(&msi)
        );

        for (name, target, needle) in [
            ("gone", dir.join("nowhere"), "is a dangling symlink"),
            ("subdir", dir.join("dist"), "is a symlink to a directory"),
        ] {
            let tree = dir.join(format!("tree-{name}"));
            std::fs::create_dir_all(&tree).unwrap();
            symlink(&target, tree.join("entry")).unwrap();
            let err = msi_with(&format!(r#"{{ src = "tree-{name}", dest = "." }}"#))
                .drop_absent_optional(&dir)
                .unwrap_err()
                .to_string();
            assert!(err.contains(needle), "{err}");
        }
    }

    #[test]
    fn references_into_an_absent_optional_directory_are_rejected() {
        // Why: with the directory gone, `app/x.exe` is not just missing, it
        // is missing because of `optional`; say so.
        let dir = optional_dir("absent-dir");
        let absent = r#"{ src = "absent", dest = "app", optional = true }"#;
        let mut msi = msi_with(absent);
        msi.main_executable = "app/x.exe".to_string();
        let err = msi.drop_absent_optional(&dir).unwrap_err().to_string();
        assert!(
            err.contains("msi: main-executable \"app/x.exe\" is an optional file that was absent"),
            "{err}"
        );
        let mut setup: SetupSection = toml::from_str(&format!(
            "arch = \"x86_64\"\nmain-executable = \"app/x.exe\"\n\
             files = [{{ src = \"dist/hello.exe\", dest = \"hello.exe\" }}, {absent}]"
        ))
        .unwrap();
        let err = setup.drop_absent_optional(&dir).unwrap_err().to_string();
        assert!(
            err.contains(
                "setup: main-executable \"app/x.exe\" is an optional file that was absent"
            ),
            "{err}"
        );
        // `app.exe` is not inside `app`: no absent-optional error (embala-msi
        // reports it as an unknown dest later).
        let mut msi = msi_with(absent);
        msi.main_executable = "app.exe".to_string();
        msi.drop_absent_optional(&dir).unwrap();
    }

    #[test]
    fn setup_targets_inside_a_directory_src_resolve() {
        let dir = tree_dir("setup-tree");
        let mut config = parse(&with_setup(
            r#"
[setup]
arch = "x86_64"
main-executable = "bin/a/b/c.exe"
files = [{ src = "tree", dest = "bin" }]
components = [{ id = "extra", label = "Extra", files = [{ src = "tree/a", dest = "extra" }] }]
shortcuts = [{ name = "C", target = "extra/b/c.exe" }]
"#,
        ))
        .expect("targets inside a directory src must load");
        let setup = config.setup.as_mut().unwrap();
        setup.drop_absent_optional(&dir).unwrap();
        assert_eq!(
            setup.installed_dests(),
            [
                "bin/a/b/c.exe",
                "bin/a/z.dll",
                "bin/b.txt",
                "extra/b/c.exe",
                "extra/z.dll"
            ]
        );
    }

    #[test]
    fn nupkg_tree_files_inherit_shim_false_only_on_exes() {
        // Why: Chocolatey shims only .exe files, so a `.ignore` beside a DLL
        // would be noise in the package.
        let dir = tree_dir("nupkg-shim");
        let mut nupkg: NupkgSection = toml::from_str(
            r#"style = "embedded"
files = [{ src = "tree", dest = "tools", shim = false }, { src = "dist", dest = "keep" }]"#,
        )
        .unwrap();
        nupkg.drop_absent_optional(&dir).unwrap();
        let shims: Vec<(&str, Option<bool>)> = nupkg
            .files
            .iter()
            .map(|f| (f.dest.as_str(), f.shim))
            .collect();
        assert_eq!(
            shims,
            [
                ("tools/a/b/c.exe", Some(false)),
                ("tools/a/z.dll", None),
                ("tools/b.txt", None),
                ("keep/hello.exe", None),
            ]
        );

        // Download style never reads src: a directory src stays one entry.
        let mut nupkg: NupkgSection = toml::from_str(
            r#"style = "download"
url = "https://e.x/a.exe"
checksum = "00"
files = [{ src = "tree", dest = "a.exe" }]"#,
        )
        .unwrap();
        nupkg.drop_absent_optional(&dir).unwrap();
        assert_eq!(nupkg.files.len(), 1);
        assert_eq!(nupkg.files[0].src, Path::new("tree"));
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_an_error_not_a_skip() {
        // Why: exists()/try_exists() report a dangling link as absent; a
        // broken staging step must fail the build, not quietly drop a file.
        let dir = optional_dir("dangling");
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("link")).unwrap();
        let err = optional_src_absent(&dir.join("link")).unwrap_err();
        assert!(err.to_string().contains("dangling symlink"), "{err}");
        let err = optional_src_absent(&dir.join("link/credentials")).unwrap_err();
        assert!(err.to_string().contains("dangling symlink"), "{err}");
        // A trailing separator makes lstat follow the link and report
        // NotFound, which must not read as an absent file.
        for spelling in ["link/", "link/."] {
            let err = optional_src_absent(&dir.join(spelling)).unwrap_err();
            assert!(err.to_string().contains("dangling symlink"), "{err}");
        }
        std::os::unix::fs::symlink(dir.join("dist/hello.exe"), dir.join("good")).unwrap();
        assert!(!optional_src_absent(&dir.join("good")).unwrap());
    }

    #[test]
    fn sign_section_parses() {
        let text = format!(
            "{}\n[sign.windows]\ncommand = \"osslsigncode sign -in $f -out $f\"\n\
             signed-stub = \"signed-stub.exe\"\n[sign.macos]\ncommand = \"rcodesign sign $f\"\n",
            fixture_toml()
        );
        let config = parse(&text).expect("sign section must parse");
        let sign = config.sign.unwrap();
        assert_eq!(
            sign.windows.as_ref().unwrap().signed_stub.as_deref(),
            Some(Path::new("signed-stub.exe"))
        );
        assert_eq!(sign.macos.unwrap().command, "rcodesign sign $f");
    }

    #[test]
    fn sign_command_without_placeholder_is_rejected() {
        let text = format!(
            "{}\n[sign.windows]\ncommand = \"osslsigncode sign cert.pfx\"\n",
            fixture_toml()
        );
        let err = parse(&text).unwrap_err().to_string();
        assert!(err.contains("must be non-empty and contain $f"), "{err}");
    }

    /// `trim_trailing` as a string, compared exactly: `Path`'s `==` ignores
    /// trailing separators, which is what these tests check.
    fn trimmed(path: &str) -> &str {
        trim_trailing(Path::new(path)).to_str().unwrap()
    }

    #[test]
    fn trim_trailing_strips_only_trailing_separators_and_dots() {
        assert_eq!(trimmed("dir/link/"), "dir/link");
        assert_eq!(trimmed("dir/link/."), "dir/link");
        assert_eq!(trimmed("dir/link//././/"), "dir/link");
        assert_eq!(trimmed("dir/./link"), "dir/./link");
        assert_eq!(trimmed("dir/link"), "dir/link");
        // A `:` mid-path is kept, not re-parsed as a drive.
        assert_eq!(trimmed("stage/c:credentials/."), "stage/c:credentials");
        assert_eq!(trimmed("dir/.."), "dir/..");
        assert_eq!(trimmed("dir/link."), "dir/link.");
        assert_eq!(trimmed("/"), "/");
        assert_eq!(trimmed("/."), "/");
        assert_eq!(trimmed("."), ".");
        assert_eq!(trimmed("./"), ".");
    }

    #[cfg(not(windows))]
    #[test]
    fn trim_trailing_keeps_backslash_on_unix() {
        assert_eq!(trimmed("dir/link\\"), "dir/link\\");
    }

    #[cfg(windows)]
    #[test]
    fn trim_trailing_windows_paths() {
        // Backslash, alone or mixed with `/`.
        assert_eq!(trimmed(r"stage\link\"), r"stage\link");
        assert_eq!(trimmed(r"stage\link\."), r"stage\link");
        assert_eq!(trimmed(r"stage\link/.\"), r"stage\link");
        // Drive-absolute: the root stays, a `:` component is kept.
        assert_eq!(
            trimmed(r"C:\stage\c:credentials\"),
            r"C:\stage\c:credentials"
        );
        assert_eq!(
            trimmed(r"C:\stage\c:credentials\."),
            r"C:\stage\c:credentials"
        );
        assert_eq!(trimmed(r"C:\"), r"C:\");
        assert_eq!(trimmed(r"C:\."), r"C:\");
        assert_eq!(trimmed("C:/"), "C:/");
        // Drive-relative: never trimmed into the prefix.
        assert_eq!(trimmed(r"C:link\"), r"C:link");
        assert_eq!(trimmed(r"C:link\."), r"C:link");
        assert_eq!(trimmed("C:"), "C:");
        assert_eq!(trimmed("C:."), "C:.");
        // UNC: the share root stays.
        assert_eq!(
            trimmed(r"\\server\share\dir\link\."),
            r"\\server\share\dir\link"
        );
        assert_eq!(trimmed(r"\\server\share\"), r"\\server\share\");
        // Verbatim: only `\` separates and `.` is literal.
        assert_eq!(
            trimmed(r"\\?\C:\stage\c:credentials\"),
            r"\\?\C:\stage\c:credentials"
        );
        assert_eq!(trimmed(r"\\?\C:\"), r"\\?\C:\");
        assert_eq!(trimmed(r"\\?\C:\dir\link/"), r"\\?\C:\dir\link/");
        assert_eq!(trimmed(r"\\?\C:\dir\."), r"\\?\C:\dir\.");
        assert_eq!(
            trimmed(r"\\?\UNC\server\share\link\"),
            r"\\?\UNC\server\share\link"
        );
    }

    /// The fixture with its `[nupkg]` section replaced by `block`.
    fn with_nupkg(block: &str) -> String {
        let base = fixture_toml();
        let start = base.find("\n[nupkg]").unwrap();
        let end = base.find("\n[setup]").unwrap();
        format!("{}\n{block}\n{}", &base[..start], &base[end..])
    }

    fn nupkg_err(block: &str) -> String {
        format!("{:#}", parse(&with_nupkg(block)).unwrap_err())
    }

    const HELLO: &str = r#"{ src = "dist/hello.exe", dest = "hello.exe" }"#;

    #[test]
    fn nupkg_scripts_and_shim_parse_and_resolve() {
        let config = parse(&with_nupkg(
            r#"[nupkg]
style = "embedded"
scripts = { install = "scripts/setup.ps1", uninstall = "scripts/remove.ps1", before-modify = "scripts/pre.ps1" }
files = [{ src = "dist/hello.exe", dest = "hello.exe", shim = false }]"#,
        ))
        .unwrap();
        let nupkg = config.nupkg.as_ref().unwrap();
        assert!(nupkg.warning().is_none());
        let spec = nupkg.spec(&config.package, Path::new("cfg")).unwrap();
        let embala_nupkg::Style::Embedded { files, scripts } = spec.style else {
            panic!("embedded style expected");
        };
        assert!(!files[0].shim);
        let Some(embala_nupkg::Scripts::Supplied {
            install,
            uninstall,
            before_modify,
        }) = scripts
        else {
            panic!("supplied scripts expected");
        };
        // Relative to the config directory, like files[].src.
        assert_eq!(install, Path::new("cfg/scripts/setup.ps1"));
        assert_eq!(
            uninstall.as_deref(),
            Some(Path::new("cfg/scripts/remove.ps1"))
        );
        assert_eq!(
            before_modify.as_deref(),
            Some(Path::new("cfg/scripts/pre.ps1"))
        );
    }

    #[test]
    fn nupkg_scripts_value_error_names_both_forms() {
        for value in [r#""gen""#, "true"] {
            let err = nupkg_err(&format!(
                "[nupkg]\nstyle = \"embedded\"\nscripts = {value}\nfiles = [{HELLO}]"
            ));
            assert!(
                err.contains(r#""generate" or a table { install = "#),
                "{value}: {err}"
            );
        }
        let err = nupkg_err(&format!(
            "[nupkg]\nstyle = \"embedded\"\nscripts = {{ install = \"a.ps1\", postinstall = \"b.ps1\" }}\nfiles = [{HELLO}]"
        ));
        assert!(err.contains("unknown field `postinstall`"), "{err}");
    }

    #[test]
    fn nupkg_rejects_new_keys_where_they_cannot_work() {
        let download = "style = \"download\"\nurl = \"http://example.com/hello.exe\"\n\
                        checksum = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"";
        let cases = [
            // Download writes its own install script.
            (
                format!("{download}\nscripts = {{ install = \"a.ps1\" }}\nfiles = [{HELLO}]"),
                "nupkg: scripts and shim are not valid with style \"download\"",
            ),
            (
                format!(
                    "{download}\nfiles = [{{ src = \"dist/hello.exe\", dest = \"hello.exe\", shim = true }}]"
                ),
                "nupkg: scripts and shim are not valid with style \"download\"",
            ),
            (
                format!("style = \"plain\"\nfiles = [{HELLO}]"),
                "nupkg: style \"plain\" requires scripts",
            ),
            (
                "style = \"plain\"\nscripts = { install = \"a.ps1\" }\n\
                 files = [{ src = \"dist/hello.exe\", dest = \"hello.exe\", shim = false }]"
                    .to_string(),
                "nupkg: shim = false has no effect with style \"plain\"",
            ),
            (
                format!(
                    "style = \"plain\"\nscripts = {{ install = \"a.ps1\" }}\nurl = \"http://x\"\nfiles = [{HELLO}]"
                ),
                "nupkg: url/checksum are only valid with style \"download\"",
            ),
            (
                format!(
                    "style = \"embedded\"\nscripts = {{ uninstall = \"a.ps1\" }}\nfiles = [{HELLO}]"
                ),
                "nupkg: a scripts table requires install",
            ),
            // One source per script, either name set, any case.
            (
                "style = \"embedded\"\nscripts = { install = \"a.ps1\" }\n\
                 files = [{ src = \"dist/hello.exe\", dest = \"Install.ps1\" }]"
                    .to_string(),
                "nupkg: dest \"Install.ps1\" collides with an install script name",
            ),
            (
                "style = \"plain\"\nscripts = { install = \"a.ps1\" }\n\
                 files = [{ src = \"dist/hello.exe\", dest = \"chocolateyinstall.ps1\" }]"
                    .to_string(),
                "nupkg: dest \"chocolateyinstall.ps1\" collides with an install script name",
            ),
            (
                "style = \"embedded\"\nfiles = [\n\
                 { src = \"dist/hello.exe\", dest = \"hello.exe\", shim = false },\n\
                 { src = \"dist/hello.exe\", dest = \"Hello.exe.ignore\" },\n]"
                    .to_string(),
                "nupkg: dest \"Hello.exe.ignore\" collides with the .ignore file generated for \"hello.exe\"",
            ),
        ];
        for (keys, expected) in cases {
            let err = nupkg_err(&format!("[nupkg]\n{keys}"));
            assert!(err.contains(expected), "{keys}\n=> {err}");
        }
    }

    #[test]
    fn nupkg_generate_needs_a_directory_display_name() {
        // The generated install creates "<display-name> (nupkg)", so a name
        // Windows cannot use as a directory fails at load, before any build.
        let generate =
            format!("[nupkg]\nstyle = \"embedded\"\nscripts = \"generate\"\nfiles = [{HELLO}]");
        let text = with_nupkg(&generate).replace(
            "display-name = \"Embala Hello\"",
            "display-name = \"Hello: World\"",
        );
        let err = format!("{:#}", parse(&text).unwrap_err());
        assert!(
            err.contains("package.display-name must be a valid Windows directory name"),
            "{err}"
        );
        let config = parse(&with_nupkg(&generate)).unwrap();
        assert!(matches!(
            config.nupkg.unwrap().scripts,
            Some(NupkgScripts::Generate)
        ));
    }

    #[test]
    fn nupkg_install_without_uninstall_warns() {
        // Decision: embala cannot generate an uninstall for a script it did
        // not write, so it builds and says so.
        let config = parse(&with_nupkg(&format!(
            "[nupkg]\nstyle = \"plain\"\nscripts = {{ install = \"a.ps1\" }}\nfiles = [{HELLO}]"
        )))
        .unwrap();
        let warning = config.nupkg.unwrap().warning().expect("a warning");
        assert!(warning.starts_with("nupkg: warning:"), "{warning}");
        assert!(warning.contains("no uninstall script"), "{warning}");
    }

    #[test]
    fn shim_is_a_nupkg_only_key() {
        let shimmed = r#"{ src = "dist/hello.exe", dest = "hello.exe", shim = false }"#;
        let msi = fixture_toml().replacen(HELLO, shimmed, 1);
        assert!(msi.contains("[msi]") && msi.find(shimmed) < msi.find("[app]"));
        let err = format!("{:#}", parse(&msi).unwrap_err());
        assert!(err.contains("unknown field `shim`"), "{err}");
        let setup = with_setup(&format!(
            "\n[setup]\narch = \"x86_64\"\nfiles = [{shimmed}]\n"
        ));
        let err = format!("{:#}", parse(&setup).unwrap_err());
        assert!(err.contains("unknown field `shim`"), "{err}");
    }
}
