//! Finds libtiff and links it.
//!
//! This crate never compiles C. The library comes from the system:
//!
//! | Variable | Effect |
//! |---|---|
//! | *(none)* | pkg-config `libtiff-4`, linked dynamically |
//! | `OSML_LIBTIFF_SYS_LIB_DIR` | Link from this directory instead; pkg-config is not consulted. May be a path list (`:`-separated, `;` on Windows): libtiff and each compression library is taken from the first directory that holds it |
//! | `OSML_LIBTIFF_SYS_INCLUDE_DIR` | The directory holding `tiffio.h` and `tiffvers.h`; its version macros are what the version guard reads |
//! | `OSML_LIBTIFF_SYS_STATIC=1` | Link `libtiff.a` and its compression libraries statically; requires `_LIB_DIR` |
//!
//! **libjpeg comes from `osml-libjpeg-turbo-sys`.** This crate depends on it
//! rather than linking libjpeg itself, so a static build carries one copy.
//! Cargo puts a crate's link arguments ahead of its dependencies', which
//! places libjpeg after the libtiff that calls it.
//!
//! **Static libtiff brings its other dependencies.** A static libtiff leaves
//! its codecs' calls unresolved, so static mode also links, after libtiff and
//! in dependency order (GNU ld does not rescan an archive it has passed):
//! LERC (`libLerc.a`), zstd (`libzstd.a`), and libdeflate (`libdeflate.a`),
//! which must be in `_LIB_DIR`; then liblzma and zlib, from `_LIB_DIR` when
//! their archives are there and from the system otherwise; then the C++
//! runtime LERC needs (and `CoreFoundation` on macOS). This is the codec set
//! `osml-imagery-io` ships; a libtiff configured differently needs dynamic
//! linking. Static linking on MSVC is not supported yet.
//!
//! **Version guard.** The committed declarations were generated from libtiff
//! 4.7 headers, so the found library must be major 4, minor ≥ 7. The version
//! comes from `_INCLUDE_DIR/tiffvers.h` when set, otherwise from
//! `pkgconfig/libtiff-4.pc` under a `_LIB_DIR` entry (read as a file) in
//! `_LIB_DIR` mode, or from `pkg-config --modversion`. A build that cannot
//! determine the version fails rather than linking against a layout the
//! declarations do not match.
//!
//! Metadata for dependents (`links = "osml_tiff"`): `DEP_OSML_TIFF_VERSION`,
//! `DEP_OSML_TIFF_STATIC` (`1` or `0`), and, when known,
//! `DEP_OSML_TIFF_INCLUDE` and `DEP_OSML_TIFF_LIB_DIR` (the directory libtiff
//! itself came from).
//!
//! The functions are `pub` so `tests/version_guard.rs` can include this file
//! as a module and test the guard without running a build.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const ENV_PREFIX: &str = "OSML_LIBTIFF_SYS";
pub const LIB_NAME: &str = "tiff";
pub const PKG_CONFIG_NAME: &str = "libtiff-4";
pub const VERSION_HEADER: &str = "tiffvers.h";
/// The `(major, minor, micro)` macros in `tiffvers.h` (libtiff ≥ 4.5).
pub const VERSION_MACROS: [&str; 3] = [
    "TIFFLIB_MAJOR_VERSION",
    "TIFFLIB_MINOR_VERSION",
    "TIFFLIB_MICRO_VERSION",
];
pub const REQUIRED_MAJOR: u32 = 4;
pub const MIN_MINOR: u32 = 7;

/// How static mode finds one of libtiff's compression libraries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepSource {
    /// The archive must be in `_LIB_DIR`.
    Archive,
    /// The archive when `_LIB_DIR` has it, otherwise the system library.
    ArchiveOrSystem,
}

/// libtiff's compression libraries, in static link order (after libtiff).
pub const STATIC_DEPS: [(&str, DepSource); 5] = [
    ("Lerc", DepSource::Archive),
    ("zstd", DepSource::Archive),
    ("deflate", DepSource::Archive),
    ("lzma", DepSource::ArchiveOrSystem),
    ("z", DepSource::ArchiveOrSystem),
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for suffix in ["STATIC", "LIB_DIR", "INCLUDE_DIR"] {
        println!("cargo:rerun-if-env-changed={ENV_PREFIX}_{suffix}");
    }
    for var in [
        "PKG_CONFIG",
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    println!("cargo:rerun-if-env-changed=DOCS_RS");

    // docs.rs only documents the crate, in an image that may lack the library or
    // carry one older than the version guard allows. Documentation links nothing,
    // so skip finding the library (and the guard) there.
    if std::env::var_os("DOCS_RS").is_some() {
        return;
    }

    let settings = Settings::from_env(|name| std::env::var(name).ok());
    match resolve(&settings) {
        Ok(link) => link.emit(settings.static_link),
        Err(msg) => {
            eprintln!("error: osml-libtiff-sys: {msg}");
            std::process::exit(1);
        }
    }
}

/// A `major.minor.patch` library version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parses `4.7` or `4.7.0` (any suffix after the patch number is ignored).
pub fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts
        .next()
        .map(|p| {
            p.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    Some(Version {
        major,
        minor,
        patch,
    })
}

/// Reads the `TIFFLIB_{MAJOR,MINOR,MICRO}_VERSION` macros from
/// `<include_dir>/tiffvers.h`.
pub fn header_version(include_dir: &Path) -> Result<Version, String> {
    let header = include_dir.join(VERSION_HEADER);
    let text = std::fs::read_to_string(&header).map_err(|e| {
        format!(
            "cannot read {} ({e}); {ENV_PREFIX}_INCLUDE_DIR must be the directory holding \
             tiffio.h and {VERSION_HEADER} (e.g. <prefix>/include)",
            header.display()
        )
    })?;
    let macro_value = |name: &str| {
        text.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("#define") && words.next() == Some(name))
                .then(|| words.next()?.parse::<u32>().ok())
                .flatten()
        })
    };
    match VERSION_MACROS.map(macro_value) {
        [Some(major), Some(minor), Some(patch)] => Ok(Version {
            major,
            minor,
            patch,
        }),
        _ => Err(format!(
            "{} does not define {} (libtiff older than 4.5, or not libtiff)",
            header.display(),
            VERSION_MACROS.join("/")
        )),
    }
}

/// Reads the `Version:` field of a pkg-config `.pc` file.
pub fn pc_file_version(pc_file: &Path) -> Result<Version, String> {
    let text = std::fs::read_to_string(pc_file)
        .map_err(|e| format!("cannot read {} ({e})", pc_file.display()))?;
    text.lines()
        .find_map(|line| line.strip_prefix("Version:"))
        .and_then(parse_version)
        .ok_or_else(|| format!("{} has no parsable Version: field", pc_file.display()))
}

/// The guard: the pinned major, and at least the pinned minor.
pub fn check_version(version: Version, source: &str) -> Result<(), String> {
    if version.major == REQUIRED_MAJOR && version.minor >= MIN_MINOR {
        return Ok(());
    }
    Err(format!(
        "found libtiff {version} ({source}), but these bindings were generated for libtiff \
         {REQUIRED_MAJOR}.x with x >= {MIN_MINOR}. Install libtiff {REQUIRED_MAJOR}.{MIN_MINOR} \
         or newer within major {REQUIRED_MAJOR}, or point {ENV_PREFIX}_LIB_DIR / \
         {ENV_PREFIX}_INCLUDE_DIR at one"
    ))
}

/// The build script's inputs.
#[derive(Debug, Default)]
pub struct Settings {
    pub static_link: bool,
    /// `_LIB_DIR`, split as a path list; empty when unset.
    pub lib_dirs: Vec<PathBuf>,
    pub include_dir: Option<PathBuf>,
    /// `CARGO_CFG_TARGET_OS`.
    pub target_os: String,
    pub msvc: bool,
}

impl Settings {
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let value = |suffix: &str| var(&format!("{ENV_PREFIX}_{suffix}")).filter(|v| !v.is_empty());
        Settings {
            static_link: value("STATIC").as_deref() == Some("1"),
            lib_dirs: value("LIB_DIR")
                .map(|v| {
                    std::env::split_paths(&v)
                        .filter(|p| !p.as_os_str().is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            include_dir: value("INCLUDE_DIR").map(PathBuf::from),
            target_os: var("CARGO_CFG_TARGET_OS").unwrap_or_default(),
            msvc: var("CARGO_CFG_TARGET_ENV").as_deref() == Some("msvc"),
        }
    }
}

/// What to tell Cargo.
#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub search_dirs: Vec<PathBuf>,
    /// `rustc-link-lib` values in link order, e.g. `static=tiff`.
    pub libs: Vec<String>,
    pub include_dir: Option<PathBuf>,
    /// The `_LIB_DIR` entry libtiff came from, when set.
    pub lib_dir: Option<PathBuf>,
    pub version: Version,
}

impl Link {
    fn emit(&self, static_link: bool) {
        for dir in &self.search_dirs {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
        for lib in &self.libs {
            println!("cargo:rustc-link-lib={lib}");
        }
        if let Some(dir) = &self.include_dir {
            println!("cargo:include={}", dir.display());
        }
        if let Some(dir) = &self.lib_dir {
            println!("cargo:lib_dir={}", dir.display());
        }
        println!("cargo:static={}", u8::from(static_link));
        println!("cargo:version={}", self.version);
    }
}

/// Decides how to link, and applies the version guard.
pub fn resolve(settings: &Settings) -> Result<Link, String> {
    if settings.lib_dirs.is_empty() {
        if settings.static_link {
            return Err(format!(
                "{ENV_PREFIX}_STATIC=1 requires {ENV_PREFIX}_LIB_DIR, the directory (or path \
                 list) holding libtiff.a and the libLerc.a, libzstd.a, and libdeflate.a it \
                 calls (pkg-config is not consulted for static builds)"
            ));
        }
        return resolve_pkg_config(settings);
    }
    resolve_lib_dir(settings)
}

/// The first `_LIB_DIR` entry holding `file`.
fn find_in(dirs: &[PathBuf], file: &str) -> Option<PathBuf> {
    dirs.iter().find(|d| d.join(file).is_file()).cloned()
}

fn archive_name(lib: &str) -> String {
    format!("lib{lib}.a")
}

fn resolve_lib_dir(settings: &Settings) -> Result<Link, String> {
    let dirs = &settings.lib_dirs;
    let listed = || {
        dirs.iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if settings.static_link && settings.msvc {
        return Err(format!(
            "{ENV_PREFIX}_STATIC=1 is not supported on MSVC targets yet; link libtiff \
             dynamically there"
        ));
    }

    let version = match &settings.include_dir {
        Some(dir) => {
            let v = header_version(dir)?;
            check_version(v, &format!("{}", dir.join(VERSION_HEADER).display()))?;
            v
        }
        None => {
            let pc = format!("pkgconfig/{PKG_CONFIG_NAME}.pc");
            let Some(dir) = find_in(dirs, &pc) else {
                return Err(format!(
                    "cannot determine the libtiff version in {}: set {ENV_PREFIX}_INCLUDE_DIR \
                     to the directory holding {VERSION_HEADER}",
                    listed()
                ));
            };
            let pc_file = dir.join(pc);
            let v = pc_file_version(&pc_file)?;
            check_version(v, &format!("{}", pc_file.display()))?;
            v
        }
    };

    if !settings.static_link {
        return Ok(Link {
            search_dirs: dirs.clone(),
            libs: vec![format!("dylib={LIB_NAME}")],
            include_dir: settings.include_dir.clone(),
            lib_dir: dirs.first().cloned(),
            version,
        });
    }

    let tiff_dir = find_in(dirs, &archive_name(LIB_NAME)).ok_or_else(|| {
        format!(
            "{ENV_PREFIX}_STATIC=1 but {} is not in {ENV_PREFIX}_LIB_DIR ({})",
            archive_name(LIB_NAME),
            listed()
        )
    })?;
    let mut search_dirs = vec![tiff_dir.clone()];
    let mut libs = vec![format!("static={LIB_NAME}")];
    for (lib, source) in STATIC_DEPS {
        match (find_in(dirs, &archive_name(lib)), source) {
            (Some(dir), _) => {
                if !search_dirs.contains(&dir) {
                    search_dirs.push(dir);
                }
                libs.push(format!("static={lib}"));
            }
            (None, DepSource::ArchiveOrSystem) => libs.push(format!("dylib={lib}")),
            (None, DepSource::Archive) => {
                return Err(format!(
                    "{ENV_PREFIX}_STATIC=1 but {} (which the static libtiff calls) is not in \
                     {ENV_PREFIX}_LIB_DIR ({}); add its directory to the path list",
                    archive_name(lib),
                    listed()
                ))
            }
        }
    }
    // LERC is C++.
    if settings.target_os == "macos" || settings.target_os == "ios" {
        libs.push("dylib=c++".into());
        libs.push("framework=CoreFoundation".into());
    } else {
        libs.push("dylib=stdc++".into());
    }
    Ok(Link {
        search_dirs,
        libs,
        include_dir: settings.include_dir.clone(),
        lib_dir: Some(tiff_dir),
        version,
    })
}

fn resolve_pkg_config(settings: &Settings) -> Result<Link, String> {
    let (version, source) = match &settings.include_dir {
        Some(dir) => (
            header_version(dir)?,
            format!("{}", dir.join(VERSION_HEADER).display()),
        ),
        None => {
            let modversion = pkg_config(&["--modversion"])?;
            let v = parse_version(&modversion).ok_or_else(|| {
                format!(
                    "pkg-config reported an unparsable {PKG_CONFIG_NAME} version {modversion:?}"
                )
            })?;
            (v, format!("pkg-config {PKG_CONFIG_NAME}"))
        }
    };
    check_version(version, &source)?;

    let search_dirs: Vec<PathBuf> = pkg_config(&["--libs-only-L"])?
        .split_whitespace()
        .filter_map(|f| f.strip_prefix("-L"))
        .map(PathBuf::from)
        .collect();
    let libs: Vec<String> = pkg_config(&["--libs-only-l"])?
        .split_whitespace()
        .filter_map(|f| f.strip_prefix("-l"))
        .map(|name| format!("dylib={name}"))
        .collect();
    if libs.is_empty() {
        return Err(format!(
            "pkg-config --libs {PKG_CONFIG_NAME} names no library"
        ));
    }
    let include_dir = settings.include_dir.clone().or_else(|| {
        pkg_config(&["--cflags-only-I"])
            .ok()?
            .split_whitespace()
            .find_map(|f| f.strip_prefix("-I"))
            .map(PathBuf::from)
    });
    Ok(Link {
        search_dirs,
        libs,
        include_dir,
        lib_dir: None,
        version,
    })
}

fn pkg_config(args: &[&str]) -> Result<String, String> {
    let program = std::env::var("PKG_CONFIG").unwrap_or_else(|_| "pkg-config".into());
    let not_found = |detail: String| {
        format!(
            "could not find {PKG_CONFIG_NAME} with pkg-config ({detail}). Install the libtiff \
             {REQUIRED_MAJOR}.{MIN_MINOR}+ development package and pkg-config (macOS: `brew \
             install libtiff pkg-config`), or set {ENV_PREFIX}_LIB_DIR and \
             {ENV_PREFIX}_INCLUDE_DIR"
        )
    };
    let output = Command::new(&program)
        .args(args)
        .arg(PKG_CONFIG_NAME)
        .output()
        .map_err(|e| not_found(format!("cannot run `{program}`: {e}")))?;
    if !output.status.success() {
        return Err(not_found(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
