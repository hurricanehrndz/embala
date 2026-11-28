//! WiX-less MSI builder.
//!
//! Writes the Windows Installer database (CFB container + relational tables +
//! embedded MSZIP cabinet) directly via the `msi` and `cab` crates, so MSIs
//! build on any OS with no WiX, Wine, or .NET.
//!
//! Scope for v1: install files to Program Files, Start-menu shortcut,
//! Add/Remove Programs entry, clean uninstall, MajorUpgrade, and optionally
//! one payload file (by default the main executable) as a Windows service,
//! the install directory on the system PATH, and HKLM registry values.
//! Nothing else.
//
// Portions ported from deno desktop (cli/tools/desktop.rs),
// Copyright 2018-2026 the Deno authors, MIT license.

mod cabinet;
mod guids;
mod resort;
mod summary;
mod tables;
mod version;

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Windows Installer only supports 64-bit targets in embala.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsiArch {
    X86_64,
    Aarch64,
}

impl MsiArch {
    /// Summary-info `Template` architecture token.
    pub fn template(self) -> &'static str {
        match self {
            MsiArch::X86_64 => "x64",
            MsiArch::Aarch64 => "Arm64",
        }
    }

    /// Token used in artifact file names (`hello-0.1.0-x86_64.msi`).
    pub fn as_str(self) -> &'static str {
        match self {
            MsiArch::X86_64 => "x86_64",
            MsiArch::Aarch64 => "aarch64",
        }
    }
}

/// Service start type: `ServiceInstall.StartType` (SERVICE_AUTO_START,
/// SERVICE_DEMAND_START, SERVICE_DISABLED).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStart {
    Auto,
    Demand,
    Disabled,
}

/// Installs `executable` (by default the main executable) as an own-process
/// service via the native
/// ServiceInstall/ServiceControl tables (no custom actions). Mirrors WiX
/// `<ServiceInstall Type="ownProcess" ErrorControl="normal">` plus
/// `<ServiceControl Start="install" Stop="both" Remove="uninstall" Wait="yes">`;
/// a `Disabled` service is not started (StartServices would fail on it).
#[derive(Debug, Clone)]
pub struct ServiceSpec {
    /// SCM service (key) name.
    pub name: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub start: ServiceStart,
    /// Command-line arguments the SCM passes to the executable.
    pub arguments: Option<String>,
    /// Dest of the payload file the service runs. `None` means
    /// `MsiSpec::main_executable`, so a UI can own the shortcut while a
    /// separate agent owns the service.
    pub executable: Option<String>,
}

/// Registry hive of a [`RegistryValue`]. Only HKLM: the package is
/// per-machine and often installed as SYSTEM (Intune, SCCM), where HKCU is
/// SYSTEM's own hive rather than any user's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryRoot {
    Hklm,
}

/// Registry data. `String` is an MSI Formatted string (`[INSTALLDIR]`,
/// `[#filekey]`, `[\[]` for a literal `[`), written as REG_SZ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryData {
    String(String),
    /// REG_DWORD (MSI's `#` prefix).
    Integer(i32),
}

/// A registry value written on install and removed on uninstall, in the
/// 64-bit view. All values share one dedicated component.
#[derive(Debug, Clone)]
pub struct RegistryValue {
    pub root: RegistryRoot,
    /// Key path below the root, `\`-separated.
    pub key: String,
    /// Value name; `None` is the key's default value.
    pub name: Option<String>,
    pub value: RegistryData,
}

/// A payload file: `src` on disk (already resolved to a real path), `dest`
/// the `/`-separated install path relative to the install directory.
#[derive(Debug, Clone)]
pub struct FileSpec {
    pub src: PathBuf,
    pub dest: String,
}

/// Everything needed to author one MSI. Deliberately independent of the
/// embala config types so the crate is usable (and signable) on its own.
#[derive(Debug, Clone)]
pub struct MsiSpec {
    /// Short machine name (registry key, artifact file name).
    pub name: String,
    /// Human name: ProductName, install folder, shortcut label.
    pub display_name: String,
    /// SemVer 2.0. ProductVersion gets the numeric x.y.z, plus a fourth
    /// field when the build metadata is a number up to 65535; the full
    /// string seeds the ProductCode. See the Upgrade table in `tables.rs`.
    pub version: String,
    /// Reverse-DNS identity; the GUID derivation seed.
    pub identifier: String,
    /// Manufacturer in ARP.
    pub publisher: String,
    /// ARP comments.
    pub description: String,
    /// ARP "more information" link.
    pub homepage: Option<String>,
    pub arch: MsiArch,
    /// Dest of the file the Start-menu shortcut targets.
    pub main_executable: String,
    pub files: Vec<FileSpec>,
    /// Register a payload file (`ServiceSpec::executable`, default
    /// `main_executable`) as a Windows service.
    pub service: Option<ServiceSpec>,
    /// Append the install directory to the system PATH (native Environment
    /// table, WiX `<Environment Name="PATH" Part="last" System="yes">`);
    /// uninstall removes just that entry.
    pub add_to_path: bool,
    /// Registry values owned by the product.
    pub registry: Vec<RegistryValue>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    // The MSI is authored in Windows-1252; non-ASCII would silently mangle.
    #[error("msi {field} must be ASCII (MSI databases are Windows-1252): {value:?}")]
    NonAscii { field: String, value: String },
    #[error("msi: no files to package")]
    NoFiles,
    // File.Sequence and Media.LastSequence are 16-bit ints.
    #[error("msi: {0} files is more than an MSI can hold (at most 32767)")]
    TooManyFiles(usize),
    #[error("msi dest {0:?} must be a relative /-separated path without empty or '..' segments")]
    InvalidDest(String),
    #[error("msi main-executable {0:?} does not match any file dest")]
    MainExecutableNotFound(String),
    #[error("msi service executable {0:?} does not match any file dest")]
    ServiceExecutableNotFound(String),
    #[error("msi: two files share the dest {0:?}")]
    DuplicateDest(String),
    #[error(
        "msi service name {0:?} must be 1-256 characters without '/' or '\\' \
         (Windows SCM rules)"
    )]
    InvalidServiceName(String),
    #[error("msi registry value {key:?} {name:?}: {reason}")]
    InvalidRegistry {
        key: String,
        name: Option<String>,
        reason: &'static str,
    },
    #[error("msi payload too large (File.FileSize is a 32-bit int): {0}")]
    FileTooLarge(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Build the `.msi` described by `spec` at `out` (parent dirs are created).
pub fn build(spec: &MsiSpec, out: &Path) -> Result<()> {
    validate(spec)?;
    let staged = tables::stage(spec)?;
    let cab_bytes = cabinet::build(&staged.files)?;

    let mut cursor = std::io::Cursor::new(Vec::<u8>::new());
    let mut package = msi::Package::create(msi::PackageType::Installer, &mut cursor)?;
    // The `msi` crate defaults the database string pool to UTF-8 (65001),
    // which msiexec rejects outright ("This installation package could not
    // be opened"): an MSI codepage must be a valid ANSI codepage. All our
    // strings are ASCII, so Windows-1252 encodes them identically.
    package.set_database_codepage(msi::CodePage::Windows1252);
    summary::write(&mut package, spec);
    tables::write(&mut package, spec, &staged)?;
    // Embed the cabinet as the stream Media.Cabinet points at (the "#"
    // prefix in the table means "internal stream of this name").
    package
        .write_stream(tables::CAB_STREAM)?
        .write_all(&cab_bytes)?;
    package.flush()?;
    drop(package);

    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(out, cursor.into_inner())?;
    // Re-sort table streams into the order msiexec demands and pin the CFB
    // wall-clock timestamps for reproducible output.
    resort::finalize(out)?;
    Ok(())
}

fn ensure_ascii(field: &str, value: &str) -> Result<()> {
    if value.is_ascii() && !value.chars().any(|c| c.is_ascii_control()) {
        Ok(())
    } else {
        Err(Error::NonAscii {
            field: field.to_string(),
            value: value.to_string(),
        })
    }
}

fn validate(spec: &MsiSpec) -> Result<()> {
    ensure_ascii("name", &spec.name)?;
    ensure_ascii("display-name", &spec.display_name)?;
    ensure_ascii("version", &spec.version)?;
    ensure_ascii("identifier", &spec.identifier)?;
    ensure_ascii("publisher", &spec.publisher)?;
    ensure_ascii("description", &spec.description)?;
    if let Some(homepage) = &spec.homepage {
        ensure_ascii("homepage", homepage)?;
    }
    ensure_ascii("main-executable", &spec.main_executable)?;
    if spec.files.is_empty() {
        return Err(Error::NoFiles);
    }
    if spec.files.len() > i16::MAX as usize {
        return Err(Error::TooManyFiles(spec.files.len()));
    }
    let mut seen = std::collections::BTreeSet::new();
    for file in &spec.files {
        ensure_ascii("file dest", &file.dest)?;
        let segments: Vec<&str> = file.dest.split('/').collect();
        if segments.iter().any(|s| s.is_empty() || *s == "..") {
            return Err(Error::InvalidDest(file.dest.clone()));
        }
        if !seen.insert(&file.dest) {
            return Err(Error::DuplicateDest(file.dest.clone()));
        }
    }
    if !spec.files.iter().any(|f| f.dest == spec.main_executable) {
        return Err(Error::MainExecutableNotFound(spec.main_executable.clone()));
    }
    if let Some(service) = &spec.service {
        ensure_ascii("service name", &service.name)?;
        // CreateService: at most 256 chars, no slashes. Brackets would be
        // expanded as properties (ServiceInstall.Name is Formatted).
        if service.name.is_empty()
            || service.name.len() > 256
            || service.name.contains(['/', '\\', '[', ']'])
        {
            return Err(Error::InvalidServiceName(service.name.clone()));
        }
        for (field, value) in [
            ("service display-name", &service.display_name),
            ("service description", &service.description),
            ("service arguments", &service.arguments),
        ] {
            if let Some(value) = value {
                ensure_ascii(field, value)?;
            }
        }
        if let Some(executable) = &service.executable {
            ensure_ascii("service executable", executable)?;
            if !spec.files.iter().any(|f| f.dest == *executable) {
                return Err(Error::ServiceExecutableNotFound(executable.clone()));
            }
        }
    }
    validate_registry(&spec.registry)
}

/// Key, Name and Value are all formatted by msiexec, so `[...]` and `{...}`
/// are allowed on purpose; only what would silently change the meaning of a
/// row is rejected.
fn validate_registry(values: &[RegistryValue]) -> Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for v in values {
        let err = |reason| Error::InvalidRegistry {
            key: v.key.clone(),
            name: v.name.clone(),
            reason,
        };
        ensure_ascii("registry key", &v.key)?;
        if v.key.split('\\').any(str::is_empty) {
            return Err(err(
                "key must be non-empty, without leading, trailing or doubled '\\'",
            ));
        }
        if let Some(name) = &v.name {
            ensure_ascii("registry name", name)?;
            // An empty Name is NULL (the default value).
            if name.is_empty() {
                return Err(err(
                    "name must be non-empty (omit it for the default value)",
                ));
            }
        }
        if let RegistryData::String(s) = &v.value {
            ensure_ascii("registry value", s)?;
            // Empty is stored as NULL, which the Registry table does not
            // read as an empty REG_SZ; `[~]` turns the value into
            // REG_MULTI_SZ.
            if s.is_empty() || s.contains("[~]") {
                return Err(err("string value must be non-empty and not contain [~]"));
            }
        }
        // Registry paths are case-insensitive.
        let id = (
            v.key.to_ascii_lowercase(),
            v.name.as_ref().map(|n| n.to_ascii_lowercase()),
        );
        if !seen.insert(id) {
            return Err(err("duplicate registry value"));
        }
    }
    Ok(())
}
