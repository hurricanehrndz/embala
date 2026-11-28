# embala

> *embalar* (es/pt): to pack.

One config, multiple installers — `.msi`, `.nupkg`, `.app`, `.pkg` — built
natively from **any host OS**, no WiX/Wine/macOS. Package **any ecosystem's
binaries** (Go, Rust, Zig, C, .NET AOT, Deno/Bun, …).

**Status: v1 in progress.** Every backend is embala's own code on top of small
format-primitive crates — no packager frameworks underneath.

## Install

Prebuilt binaries are attached to each
[release](https://github.com/hurricanehrndz/embala/releases), alongside a
`SHA256SUMS`:

| Platform | Archive |
|---|---|
| Linux x86_64 | `embala-<version>-x86_64-unknown-linux-musl.tar.gz` |
| Linux aarch64 | `embala-<version>-aarch64-unknown-linux-musl.tar.gz` |
| macOS Apple silicon | `embala-<version>-aarch64-apple-darwin.tar.gz` |
| Windows x86_64 | `embala-<version>-x86_64-pc-windows-gnu.zip` |
| Windows aarch64 | `embala-<version>-aarch64-pc-windows-gnullvm.zip` |

The Windows binaries are Authenticode-signed, and the macOS binary is signed
with a Developer ID and notarized. Every archive carries a build-provenance
attestation:

```sh
gh attestation verify embala-0.17.1-x86_64-unknown-linux-musl.tar.gz --repo hurricanehrndz/embala
```

The Linux builds are static musl — no glibc version to match, no runtime
dependencies at all. The Windows builds import only OS DLLs. The macOS build
links `libSystem` and friends, as every Mach-O binary must.

```sh
tar -xzf embala-0.17.1-x86_64-unknown-linux-musl.tar.gz
./embala-0.17.1-x86_64-unknown-linux-musl/embala --version
```

Building from source needs the dev shell once, to cross-compile the embedded
`setup.exe` stubs — see [Development](#development):

```sh
just stubs && cargo install --path crates/embala
```

## Why

Every existing packager punts on the hard installer formats: cargo-packager and
electron-builder need WiX/Wine for MSI, fpm needs macOS `pkgbuild` for `.pkg`,
goreleaser shells out to `choco.exe` for nupkg. embala consumes prebuilt artifacts
plus one config file and writes these formats natively.

| Format | Approach |
|---|---|
| `.msi` | `embala-msi`: direct Windows Installer database writing (`msi` + `cab` crates); optional `service` via native ServiceInstall/ServiceControl tables (on `main-executable` or a separate `executable`); optional `add-to-path` via the native Environment table; optional HKLM `registry` values via the native Registry table |
| `.app` | native bundle layout via `apple-bundles`, PNG→icns via `tauri-icns` |
| `.pkg` | `embala-pkg`: native flat package — `apple-xar` + `apple-bom` + cpio payload; optional `scripts` dir packed like `pkgbuild --scripts` |
| `.nupkg` (Chocolatey) | `embala-nupkg`: native OPC zip writer (`zip` + `quick-xml`) |

The core knows nothing about any build system: input is files + metadata, never a
compilation step.

Every format is verified against its real target, not just unit-tested:
the `.msi` installs via `msiexec` on Windows 11, and `just nupkg-e2e` runs
the `.nupkg` on Windows 11: `choco install`, upgrade, a locked upgrade and
uninstall, a `display-name` rename and uninstall of a `scripts = "generate"`
package, the same scripts run as SYSTEM without Chocolatey, an embedded
package still shimmed, and a plain package refused by its guard. The `.app`
launches via `open` and the `.pkg` installs via
`installer` on macOS 26. The pkg/BOM/cpio and MSI writers are additionally
differential-tested against Apple's `pkgbuild`/`productbuild`/`mkbom` and
against msitools respectively.

## Versions

`[package].version` (or `--version`) is [SemVer 2.0](https://semver.org):
`x.y.z`, an optional prerelease, and optional build metadata. `1.2.3`,
`1.2.3-beta.1` and `1.2.3-dev.4+g1a2b3c` are all valid. The older four-part
`x.y.z.build` form is rejected.

Artifact file names that include the version carry the full string. Inside
each format:

| Format | What it stores |
| --- | --- |
| `setup.exe` | The full string in the `FileVersion` and `ProductVersion` strings and in `DisplayVersion`. The numeric VERSIONINFO fields get `x.y.z.N`. |
| `.pkg` | The full string. |
| `.nupkg` | The full string. |
| `.app` | The full string in `CFBundleVersion` and `CFBundleShortVersionString`. Apple documents these as integers only and the App Store enforces that. |
| `.msi` | `x.y.z` or `x.y.z.N` in `ProductVersion`, which Windows Installer requires to be numeric. |

`N` is the build metadata when it is a plain number no higher than 65535, so
`1.2.3+42` and `1.2.3-beta.1+42` both give `1.2.3.42`. Any other metadata, such
as a commit hash, leaves `N` at 0 in the `setup.exe` and off the `.msi`.

Windows Installer never sees the prerelease and ignores the fourth field when
it compares versions, so the `.msi` replaces any install with the same `x.y.z`. Going from `1.2.3-beta.1` to `1.2.3-beta.2` or to `1.2.3`
upgrades, but going back from `1.2.3` to `1.2.3-beta.1` isn't blocked.

Dotted prerelease identifiers and build metadata in a `.nupkg` need Chocolatey
2.0 or newer. For older clients and the Chocolatey Community Repository, use a
prerelease that starts with a letter and has no dots, such as `1.2.3-beta1`,
and no build metadata.

Inside the `.msi`, each payload file that is a PE with a version resource
gets that file version in `File.Version`, as WiX does. On an upgrade, a
component whose installed file version is higher than the incoming one is
skipped by costing and then removed with the old product, so a file's version
must never go down between releases, and a binary must not lose its version
resource. Files that never had a version resource are unversioned and always
replaced on a major upgrade.

## MSI registry values

`[msi].registry` writes registry values on install and removes them on
uninstall:

```toml
[msi]
registry = [
  { root = "HKLM", key = 'Software\Microsoft\Windows\CurrentVersion\Run', name = "AI Usage Monitor", value = '"[INSTALLDIR]AI Usage Monitor.exe"' },
  { root = "HKLM", key = 'Software\Example\App', name = "Level", value = 1 },
]
```

- `root`: only `"HKLM"`. The MSI is per-machine and is often installed as
  SYSTEM (Intune, SCCM), where HKCU is SYSTEM's own hive, not the user's.
  Values go to the 64-bit view (not `WOW6432Node`).
- `key`: the path below the root, `\`-separated, with no leading, trailing,
  or doubled `\`. TOML literal strings (`'...'`) avoid escaping backslashes.
- `name`: the value name. Leave it out to set the key's default value.
- `value`: a string is written as REG_SZ, an integer as REG_DWORD (32-bit
  signed). Strings are MSI
  [formatted strings](https://learn.microsoft.com/en-us/windows/win32/msi/formatted)
  (`[INSTALLDIR]` expands; a literal `[` is `[\[]`). `[~]` (REG_MULTI_SZ)
  and empty strings are rejected.

All values share one component with a GUID derived from the identifier, so
they live and die with the product: uninstall removes each value.

## pkg directory sources and symlinks

A `[pkg]` file entry's `src` can be a directory. Its whole tree installs under
`dest`, and `dest = "."` puts the tree's contents directly at
`install-location`:

```toml
[pkg]
install-location = "/Applications"
files = [{ src = "dist/Hello.app", dest = "Hello.app" }]
```

- Symlinks inside the tree ship as symlinks, as `pkgbuild --root` does, with
  the target unchanged (relative, absolute, or dangling). They are never
  followed, so `.app` bundles with framework `Versions/Current` links work. A
  `src` that is itself a symlink is followed.
- Files get `0755` if executable, else `0644`. Directories get `0755`.
  Everything is owned by `root:wheel`. Setting `mode` on a directory entry is
  an error; use `[[pkg.directories]]` to set a directory's mode.
- A tree file whose dest matches another entry, or that sits where a
  directory is needed, fails the build the same way two explicit entries
  would.
- Names and link targets must be valid UTF-8. Sockets, FIFOs, and device
  files are rejected.
- `optional = true` keeps a directory `src` that is present.

## msi, nupkg and setup directory sources

In `[msi]`, `[nupkg]` and `[setup]` (top-level or in a component), a file
entry's `src` can also be a directory. Each regular file in its tree becomes
its own entry with dest `dest/<path in the tree>`, and `dest = "."` puts the
files directly in the install directory:

```toml
[setup]
main-executable = "bin/hello.exe"   # may name a file inside the tree
files = [{ src = "dist/win", dest = "bin" }]
```

- A symlink to a file ships the target's bytes. A dangling symlink, a
  symlink to a directory, and sockets, FIFOs or device files fail the build.
  A `src` that is itself a symlink to a directory is followed.
- Empty directories are not shipped. A directory `src` with no files at all
  is an error, as is `dest = "."` on a file `src`.
- Dests, and `main-executable`, shortcut targets and the msi service
  `executable`, are normalized first: `\` reads as `/`, and `./`, a trailing
  `/` and `//` are dropped, so `"./bin/"` is `"bin"`. An empty dest or one
  starting with `/` or `\` is an error; only `"."` means the install
  directory.
- Two entries with the same dest, or a file where another entry needs a
  directory (`a` and `a/z.dll`), fail the build, compared case-insensitively
  (`Foo.dll` and `foo.dll` collide on Windows).
- `optional = true` drops an absent directory. `main-executable`, a shortcut
  target or a service executable inside it is then an error, as for an
  absent file.
- `[nupkg]` `shim = false` on a directory applies to the `.exe` files in it,
  the only files Chocolatey shims. Style `"download"` never reads `src`, so
  nothing is expanded there.
- An `.msi` holds at most 32767 files.

## pkg components

A flat `[pkg]` (`files`, `directories`, `install-location`, `scripts` directly
in the section) builds one component named after `package.name` with receipt
id `package.identifier`. To ship several receipts, install locations or script
sets in one `.pkg`, list `[[pkg.component]]` tables instead:

```toml
[pkg]
enable-user-home = false          # product-level

[[pkg.component]]
name = "app"                      # receipt id defaults to <package.identifier>.app
install-location = "/Applications"
files = [{ src = "build/Foo.app/Contents/MacOS/foo", dest = "Foo.app/Contents/MacOS/foo" }]

[[pkg.component]]
name = "daemon"
identifier = "ca.example.foo.daemon"   # optional: keep an existing pkgbuild receipt
install-location = "/Library/LaunchDaemons"
files = [{ src = "launchd/foo.plist", dest = "foo.plist", mode = 0o644 }]
scripts = "pkg-scripts/daemon"
```

Components install in config order, scripts included (`productbuild --package a.pkg --package b.pkg` order, checked with `installer` on macOS
27.2), so a LaunchDaemon listed last can load its plist from `postinstall`
with everything else in place. Every component shares `package.version`,
needs at least one file, and takes `directories`, `mode` and `optional` as a
flat `[pkg]` does.

| Config | Error |
| -- | -- |
| flat payload keys and `[[pkg.component]]` together | `pkg: use either files/directories/install-location/scripts directly under [pkg] or [[pkg.component]] tables, not both` |
| neither | `pkg: needs files and install-location, or [[pkg.component]] tables` |
| a `name` outside `[A-Za-z0-9._-]`, starting with `.`, or `Distribution` | `pkg component name "..." must be [A-Za-z0-9._-]+, ...` |
| two names equal ignoring case | `pkg: two components are named "..."` |
| two identifiers equal (derived or set) | `pkg: two components share the identifier "..."` |
| two components installing the same absolute file path, or a file where another needs a directory | `pkg: components "a" and "b" both install "..."` |

Shared parent directories such as `/Library` are fine.

## nupkg install scripts and shims

By default an embedded `.nupkg` ships its files under `tools/` with no install
script, and Chocolatey shims each exe into `C:\ProgramData\chocolatey\bin`.
Three opt-in keys change that. A config that uses none of them builds the same
bytes as before they existed.

```toml
# Generated scripts: work under choco and under a script-only installer.
[nupkg]
style = "embedded"
scripts = "generate"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
```

- `scripts = "generate"` packs a generated install and uninstall script
  (Windows PowerShell 5.1, no Chocolatey cmdlets). The install copies the
  payload to `<ProgramFiles>\<display-name> (nupkg)`, for example
  `C:\Program Files\Embala Hello (nupkg)`, and appends that directory to the
  machine PATH. It records the directory under
  `HKLM\SOFTWARE\embala\nupkg\<identifier>`, so a later version with a
  different `display-name` removes the old directory. An upgrade replaces the
  directory as a whole. If a file in it is in use, install and uninstall fail
  with `<display-name> is in use; close it and retry` and change nothing. In
  an embedded package every `.exe` also gets an `.ignore` file, so Chocolatey
  does not shim on top of the PATH entry. `package.display-name` must be a
  valid Windows directory name.
- `scripts = { install = "...", uninstall = "...", before-modify = "..." }`
  packs your own scripts, from any path relative to the config, under
  `chocolateyInstall.ps1`, `chocolateyUninstall.ps1` and
  `chocolateyBeforeModify.ps1`. `install` is required. Without `uninstall`
  the build prints `nupkg: warning: scripts has no uninstall, ...`.
- `shim = false` on a file adds `tools/<dest>.ignore`, so Chocolatey does not
  shim that exe.
- `style = "plain"` builds a package that is not a Chocolatey package: the
  scripts are packed as `tools/install.ps1`, `uninstall.ps1` and
  `before-modify.ps1`, and a guard `chocolateyInstall.ps1` makes
  `choco install` fail with `<display-name> is not a Chocolatey package`.

```toml
# Own scripts, packed under Chocolatey's names. shim = false because the
# script puts hello.exe on PATH itself.
[nupkg]
style = "embedded"
scripts = { install = "scripts/install.ps1", uninstall = "scripts/uninstall.ps1" }
files = [{ src = "dist/hello.exe", dest = "hello.exe", shim = false }]

# Keep choco's shim for hello.exe, hide a helper exe (choco only).
[nupkg]
style = "embedded"
files = [
  { src = "dist/hello.exe",  dest = "hello.exe" },
  { src = "dist/helper.exe", dest = "helper.exe", shim = false },
]

# Not a Chocolatey package. scripts is required; "generate" or a table.
[nupkg]
style = "plain"
scripts = "generate"
files = [{ src = "dist/hello.exe", dest = "hello.exe" }]
```

`embala build` rejects these configs before writing anything:

| Config | Error starts with |
|---|---|
| `scripts` or `shim` with `style = "download"` | `nupkg: scripts and shim are not valid with style "download"` |
| `style = "plain"` without `scripts` | `nupkg: style "plain" requires scripts` |
| `shim = false` with `style = "plain"` | `nupkg: shim = false has no effect with style "plain"` |
| a `scripts` table without `install` | `nupkg: a scripts table requires install` |
| with `scripts` or `style = "plain"`, a dest named like any script of either set (case-insensitive) | `nupkg: dest "..." collides with an install script name` |
| a dest equal to an `.ignore` file embala emits | `nupkg: dest "..." collides with the .ignore file generated for "..."` |
| `shim` on a `[msi]` or `[setup]` file | a parse error: `` unknown field `shim`  `` |
| `scripts = "generate"` with a `display-name` that is not a valid directory name | `nupkg: scripts = "generate" installs to "<display-name> (nupkg)"` |
| `scripts = "generate"` with a dest containing `\` or `:` | `nupkg: scripts = "generate" copies dest "..." into the install directory` |

Install either the `.msi` or the generated-script `.nupkg` on a machine, not
both. They use different directories (`<display-name>` and
`<display-name> (nupkg)`) and each removes only its own PATH entry, but with
the MSI's `add-to-path` both directories end up on PATH and the first one
wins, so uninstalling it silently hands the command to the other copy.

## Inspecting installers

`embala info <file>` reports a Windows binary's VERSIONINFO or an `.msi`'s
Property table. The type comes from the file's contents, not its extension.
`--json` prints one object; without it the same data prints as `key: value`
lines.

```console
$ embala info --json vendor-setup.exe
{"file_version":"24.1.0.3","product_version":"24.1.0.3","strings":{"CompanyName":"...","FileVersion":"24.1.0.3","ProductName":"...","ProductVersion":"24.1"},"type":"pe"}
$ embala info --json vendor.msi
{"properties":{"Manufacturer":"...","ProductCode":"{...}","ProductName":"...","ProductVersion":"24.1.0","UpgradeCode":"{...}"},"type":"msi"}
```

For a PE, `file_version` and `product_version` come from the fixed
VERSIONINFO fields and `strings` is the string table named by the first
translation, the one Windows reads, unmodified. If no table matches, `strings`
is the first table and a warning goes to stderr. A PE without VERSIONINFO
still exits 0, with `null` versions and empty `strings`. Strings are read the
way Windows reads them: a value whose declared length overruns its entry (WiX
Burn bundles count it in bytes) is cut at its entry and its first NUL, and an
entry too malformed to read is skipped rather than failing the file.
For an MSI, `properties` is the whole Property table. Values are reported as
stored; nothing is converted to SemVer. Any other file, or one that can't be
parsed, exits non-zero with an error naming the file.

An installer's VERSIONINFO describes the installer, which is not always the
app it installs: self-extracting archives often carry no version, and you
have to extract the payload and run `info` on the inner exe.

## setup.exe rollback and upgrades

`setup.exe` runs `install.lua` against the `embala.*` API and journals each
change it makes. If the script raises an error, the user cancels, or setup
cannot write the uninstaller afterwards, setup rolls the run back, last change
first, and leaves the machine as it was before the run, including when the
run is an upgrade over an existing install:

- A file written by `fs.copy`, `fs.copy_tree` or `download` over an existing
  file gets the old contents back. A file the run created is deleted.
- A shortcut from `shortcut.create` over an existing one is restored.
- `arp.register` over an existing entry restores the entry's old values.
- `registry.set` and `env.set` over an existing value restore the old value.
  A value the run created is deleted, as before, and a key the run created is
  deleted only if nothing else is left in it. Setup saves values as their
  type and raw bytes, so a value of any type comes back unchanged.
- The previous `uninstall.exe`, `uninstall.lua`, `manifest.json` and
  `install.log` are left byte for byte, so the uninstaller already on disk
  still removes the previous install. A successful run replaces them, and
  removes a previous `uninstall.lua` when the new package ships none.

Before overwriting a file, setup copies it to `%TEMP%\embala-backup-<pid>`.
It deletes that directory when the run ends, unless a rollback could not
restore a file (see Limits).

Commands run by `embala.exec` are not undone, except by the `undo` command
you give with them. It runs only if this run rolls back, in reverse order
with the other changes, and the uninstaller never runs it:

```lua
local exe = embala.install_dir .. "\\app.exe"
-- Stop and remove the old service. On rollback, after the old app.exe is
-- back, install the service from it again.
embala.exec{ cmd = exe, args = { "-serviceremove" },
             undo = { cmd = exe, args = { "-serviceinstall" } } }
embala.fs.copy("app.exe", "app.exe")
embala.arp.register{ ... }
local r = embala.exec{ cmd = exe, args = { "-serviceinstall" } }
if r.code ~= 0 then error("service install failed: " .. r.code) end
```

`undo` takes `cmd`, `args` and `cwd`, like `exec`. Setup records it before the
command starts, so it runs on rollback even if the command never started or
failed. Its exit code is ignored, and a failing `undo` does not stop the rest
of the rollback. Setup waits for the `undo` process to exit, with no timeout,
but not for any process it leaves running: its input and output are discarded.
If a restore before it was skipped because the file was in use, the `undo`
runs against whatever file is on disk.

Limits:

- `fs.remove`, `fs.remove_tree` and `registry.delete` are not journaled, so
  rollback does not bring back what they removed.
- A restore fails if the file is in use, for example an exe the run started.
  Setup skips it and continues. It then keeps `%TEMP%\embala-backup-<pid>`,
  and its error message names each file it could not restore and the backup
  that holds that file's previous version.
- If the process is killed (not cancelled), nothing is rolled back. The
  previous `install.log` stays as it was. The run's records are in
  `install.log.partial` and the backups stay in `%TEMP%\embala-backup-<pid>`.
- A successful run over an existing install keeps the previous
  `install.log`'s records and adds its own, one entry per file, folder,
  shortcut, registry value, ARP entry and environment variable. So the
  uninstaller removes what any version installed, including a file or a
  setting a later version stopped shipping, and the install folder ends
  empty. Setup reads the previous log before the run's first change, from
  the folder the run finally installs to, so a script that deletes it does
  not lose its records. If the previous log exists but cannot be read or
  decoded, setup prints a line on stderr and the new log lists only this run.
  If the previous install used the other mode (per-user or per-machine, as
  its `manifest.json` records), only its files, folders and shortcuts are
  kept: its registry, ARP and environment entries may belong to another
  user, and the new uninstaller leaves them alone.
- The uninstaller deletes the registry values `registry.set` wrote, then
  each key the install created only if it has no values or subkeys left, as
  it removes a folder only if empty. So values or subkeys written later
  under such a key, by another product, an administrator or the app itself,
  survive uninstall; to remove the app's own, `registry.delete` them in
  `uninstall.lua`. The ARP entry is deleted whole.
- `install.log` and the uninstaller's files are written to a `.tmp` file
  and renamed into place, so a killed setup leaves the old file or the new
  one, never a partial one.

## Signing — SmartScreen & Gatekeeper

embala artifacts are **signable**: an optional `[sign]` section in `embala.toml`
runs your own signing tool (osslsigncode, signtool, jsign, rcodesign) on each
built `.msi` / `setup.exe` / `.app` / `.pkg`, including the embedded uninstaller.
embala never implements a signature format — it only shells out. Full guide:
**[Code Signing](https://github.com/hurricanehrndz/embala/wiki/Code-Signing)**.

```toml
[sign.windows]
command = "jsign --keystore cert.pfx --storepass pw --storetype PKCS12 $f"

[sign.macos]
command = "rcodesign sign --p12-file devid.p12 $f"
```

Read this honestly: signing removes the *unknown-publisher* prompt only for a
certificate the target machine already trusts. **A self-signed cert changes
neither SmartScreen nor Gatekeeper** for outside users. What clears those
prompts is earned reputation (SignPath's OSS program or an EV cert on Windows)
and an Apple Developer ID + notarization on macOS.

If you ship **unsigned** (or self-signed to outside users), the escape hatches
still apply:

Windows SmartScreen shows "Windows protected your PC" for MSIs downloaded via a
browser; **More info → Run anyway** proceeds. Files arriving via other channels
(network share, `scp`, CI artifacts) install without the prompt.

macOS `.app` bundles that aren't signed with a Developer ID and notarized:

- Bundles **downloaded via a browser** get the `com.apple.quarantine` xattr and
  Gatekeeper refuses to launch them with a "cannot be opened" dialog.
  Escape hatches: right-click → **Open** (once per app), or
  `xattr -d com.apple.quarantine "/path/to/Your App.app"`.
- Bundles arriving via **scp, rsync, or a local copy** carry no quarantine
  flag and run normally.
- The bundle executable must be a **Mach-O binary**: as of macOS 26,
  LaunchServices refuses to launch a bundle whose `CFBundleExecutable` is a
  script (`open` fails with error -10669, even ad-hoc signed). Direct
  execution of `Contents/MacOS/<name>` still works either way.

## Workspace

- `crates/embala` — the CLI/binary and config schema
- `crates/embala-msi` — standalone WiX-less MSI builder (independently useful)
- `crates/embala-pkg` — standalone macOS flat-package builder (xar + BOM + cpio)
- `crates/embala-nupkg` — standalone Chocolatey package builder

## Development

Uses [devenv](https://devenv.sh) + direnv:

```sh
direnv allow   # or: devenv shell
just stubs     # once per fresh clone: cross-compiles the setup.exe stubs
cargo check
```

The Windows `setup.exe` runtime stubs are build products, not committed. A fresh
clone must run `just stubs` (dev shell) once before `cargo build` / `just test`.

`msitools` (wixl, msiinfo) is included in the dev shell as the differential-testing
oracle for MSI table output.

`just nupkg-e2e` (dev shell) builds test nupkgs and checks them on a Windows 11
VM driven by the windows-test-rig `rig` script, printing a `PASS` or `FAIL` line
per check. It needs `rig` at `RIG` (default
`~/.claude/skills/windows-test-rig/scripts/rig`), a VM config named by
`RIG_E2E_VM` (default `win11-test`) whose `clean` snapshot has no Chocolatey,
and guest internet: the run installs Chocolatey from community.chocolatey.org.
It resets the VM first and resets and shuts it down at the end, and takes a
few minutes.

## Attribution

embala is MIT-licensed (see [LICENSE](LICENSE)) and stands on prior work:

- **[deno](https://github.com/denoland/deno) desktop** (MIT, © 2018–2026 the
  Deno authors) — embala-msi's MSI authoring (summary info, table shapes,
  embedded cab, the table-stream sort fix) is ported and adapted from
  `cli/tools/desktop.rs`; each ported file carries a header notice.
- **[apple-bom](https://crates.io/crates/apple-bom)** (Apache-2.0 OR MIT,
  © Gregory Szorc) — embala-pkg's `bom_builder` ports the crate's builder
  with correctness fixes (used here under the MIT option); the module header
  catalogs every divergence. The rest of the `apple-*` suite (apple-xar,
  apple-bundles) is used as regular dependencies.
- **Format references** (no code taken): Apple's `pkgbuild`/`productbuild`/
  `mkbom`/`lsbom` output and [msitools](https://gitlab.gnome.org/GNOME/msitools)'
  wixl served as differential-testing oracles;
  [bomutils](https://github.com/hogliux/bomutils)' documentation of the BOM
  format aided the dissection.
