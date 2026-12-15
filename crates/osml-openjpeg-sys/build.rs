//! Finds OpenJPEG (`libopenjp2`) and links it.
//!
//! This crate never compiles C. The library comes from the system:
//!
//! | Variable | Effect |
//! |---|---|
//! | *(none)* | pkg-config `libopenjp2`, linked dynamically |
//! | `OSML_OPENJPEG_SYS_LIB_DIR` | Link from this directory instead; pkg-config is not consulted |
//! | `OSML_OPENJPEG_SYS_INCLUDE_DIR` | The directory holding `openjpeg.h` and `opj_config.h`; its version macros are what the version guard reads |
//! | `OSML_OPENJPEG_SYS_STATIC=1` | Link `libopenjp2.a` statically; requires `_LIB_DIR` |
//!
//! **Version guard.** The found library must be OpenJPEG 2.5.3 or newer within
//! major 2. The committed declarations were generated from the 2.5.3 headers
//! (their API is 2.5's), and earlier 2.5 releases crash in the encoder: TLM
//! writing segfaults before 2.5.3 (uclouvain/openjpeg#1538). The version
//! comes from `_INCLUDE_DIR/opj_config.h` when set, otherwise from
//! `_LIB_DIR/pkgconfig/libopenjp2.pc` (read as a file) in `_LIB_DIR` mode, or
//! from `pkg-config --modversion`. A build that cannot determine the version
//! fails rather than linking against a layout the declarations do not match.
//!
//! Metadata for dependents (`links = "osml_openjp2"`): `DEP_OSML_OPENJP2_VERSION`
//! and, when known, `DEP_OSML_OPENJP2_INCLUDE`.
//!
//! The functions are `pub` so `tests/version_guard.rs` can include this file
//! as a module and test the guard without running a build.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const ENV_PREFIX: &str = "OSML_OPENJPEG_SYS";
pub const LIB_NAME: &str = "openjp2";
pub const PKG_CONFIG_NAME: &str = "libopenjp2";
pub const VERSION_HEADER: &str = "opj_config.h";
pub const REQUIRED_MAJOR: u32 = 2;
pub const MIN_MINOR: u32 = 5;
pub const MIN_PATCH: u32 = 3;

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
        Ok(link) => link.emit(),
        Err(msg) => {
            eprintln!("error: osml-openjpeg-sys: {msg}");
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

/// Parses `2.5` or `2.5.3` (any suffix after the patch number is ignored).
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

/// Reads `OPJ_VERSION_MAJOR`/`_MINOR`/`_BUILD` from `<include_dir>/opj_config.h`.
pub fn header_version(include_dir: &Path) -> Result<Version, String> {
    let header = include_dir.join(VERSION_HEADER);
    let text = std::fs::read_to_string(&header).map_err(|e| {
        format!(
            "cannot read {} ({e}); {ENV_PREFIX}_INCLUDE_DIR must be the directory holding \
             openjpeg.h and {VERSION_HEADER} (e.g. <prefix>/include/openjpeg-2.5)",
            header.display()
        )
    })?;
    let macro_value = |name: &str| -> Option<u32> {
        text.lines().find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("#define") && words.next() == Some(name))
                .then(|| words.next()?.parse().ok())
                .flatten()
        })
    };
    match (
        macro_value("OPJ_VERSION_MAJOR"),
        macro_value("OPJ_VERSION_MINOR"),
    ) {
        (Some(major), Some(minor)) => Ok(Version {
            major,
            minor,
            patch: macro_value("OPJ_VERSION_BUILD").unwrap_or(0),
        }),
        _ => Err(format!(
            "{} does not define OPJ_VERSION_MAJOR and OPJ_VERSION_MINOR",
            header.display()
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

/// The guard: the pinned major, and at least the pinned minor and patch.
pub fn check_version(version: Version, source: &str) -> Result<(), String> {
    if version.major == REQUIRED_MAJOR && (version.minor, version.patch) >= (MIN_MINOR, MIN_PATCH) {
        return Ok(());
    }
    Err(format!(
        "found OpenJPEG {version} ({source}), but this crate requires OpenJPEG \
         {REQUIRED_MAJOR}.{MIN_MINOR}.{MIN_PATCH} or newer within major {REQUIRED_MAJOR} \
         (earlier 2.5 releases crash in the encoder). Install OpenJPEG \
         {REQUIRED_MAJOR}.{MIN_MINOR}.{MIN_PATCH} or newer, or point \
         {ENV_PREFIX}_LIB_DIR / {ENV_PREFIX}_INCLUDE_DIR at one"
    ))
}

/// The build script's inputs.
#[derive(Debug, Default)]
pub struct Settings {
    pub static_link: bool,
    pub lib_dir: Option<PathBuf>,
    pub include_dir: Option<PathBuf>,
    pub msvc: bool,
}

impl Settings {
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        let path = |suffix: &str| {
            var(&format!("{ENV_PREFIX}_{suffix}"))
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Settings {
            static_link: var(&format!("{ENV_PREFIX}_STATIC")).as_deref() == Some("1"),
            lib_dir: path("LIB_DIR"),
            include_dir: path("INCLUDE_DIR"),
            msvc: var("CARGO_CFG_TARGET_ENV").as_deref() == Some("msvc"),
        }
    }
}

/// What to tell Cargo.
#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub search_dirs: Vec<PathBuf>,
    /// `rustc-link-lib` values, e.g. `static=openjp2`.
    pub libs: Vec<String>,
    pub include_dir: Option<PathBuf>,
    pub version: Version,
}

impl Link {
    fn emit(&self) {
        for dir in &self.search_dirs {
            println!("cargo:rustc-link-search=native={}", dir.display());
        }
        for lib in &self.libs {
            println!("cargo:rustc-link-lib={lib}");
        }
        if let Some(dir) = &self.include_dir {
            println!("cargo:include={}", dir.display());
        }
        println!("cargo:version={}", self.version);
    }
}

/// Decides how to link, and applies the version guard.
pub fn resolve(settings: &Settings) -> Result<Link, String> {
    let link = match &settings.lib_dir {
        Some(lib_dir) => resolve_lib_dir(settings, lib_dir)?,
        None if settings.static_link => {
            return Err(format!(
                "{ENV_PREFIX}_STATIC=1 requires {ENV_PREFIX}_LIB_DIR, the directory holding \
                 the static {} archive (pkg-config is not consulted for static builds)",
                static_archive_name(settings.msvc)
            ))
        }
        None => resolve_pkg_config(settings)?,
    };
    Ok(link)
}

fn static_archive_name(msvc: bool) -> String {
    if msvc {
        format!("{LIB_NAME}.lib")
    } else {
        format!("lib{LIB_NAME}.a")
    }
}

fn resolve_lib_dir(settings: &Settings, lib_dir: &Path) -> Result<Link, String> {
    if settings.static_link {
        let archive = lib_dir.join(static_archive_name(settings.msvc));
        if !archive.is_file() {
            return Err(format!(
                "{ENV_PREFIX}_STATIC=1 but {} does not exist",
                archive.display()
            ));
        }
    }

    let version = match &settings.include_dir {
        Some(dir) => {
            let v = header_version(dir)?;
            check_version(v, &format!("{}", dir.join(VERSION_HEADER).display()))?;
            v
        }
        None => {
            let pc_file = lib_dir
                .join("pkgconfig")
                .join(format!("{PKG_CONFIG_NAME}.pc"));
            if !pc_file.is_file() {
                return Err(format!(
                    "cannot determine the OpenJPEG version in {}: set {ENV_PREFIX}_INCLUDE_DIR \
                     to the directory holding {VERSION_HEADER}",
                    lib_dir.display()
                ));
            }
            let v = pc_file_version(&pc_file)?;
            check_version(v, &format!("{}", pc_file.display()))?;
            v
        }
    };

    let kind = if settings.static_link {
        "static"
    } else {
        "dylib"
    };
    Ok(Link {
        search_dirs: vec![lib_dir.to_path_buf()],
        libs: vec![format!("{kind}={LIB_NAME}")],
        include_dir: settings.include_dir.clone(),
        version,
    })
}

fn resolve_pkg_config(settings: &Settings) -> Result<Link, String> {
    let modversion = pkg_config(&["--modversion"])?;
    let (version, source) = match &settings.include_dir {
        Some(dir) => (
            header_version(dir)?,
            format!("{}", dir.join(VERSION_HEADER).display()),
        ),
        None => (
            parse_version(&modversion).ok_or_else(|| {
                format!(
                    "pkg-config reported an unparsable {PKG_CONFIG_NAME} version {modversion:?}"
                )
            })?,
            "pkg-config".to_string(),
        ),
    };
    check_version(version, &source)?;

    let search_dirs = pkg_config(&["--libs-only-L"])?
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
        version,
    })
}

fn pkg_config(args: &[&str]) -> Result<String, String> {
    let program = std::env::var("PKG_CONFIG").unwrap_or_else(|_| "pkg-config".into());
    let not_found = |detail: String| {
        format!(
            "could not find {PKG_CONFIG_NAME} with pkg-config ({detail}). Install the OpenJPEG \
             {REQUIRED_MAJOR}.{MIN_MINOR}.{MIN_PATCH}+ development package and pkg-config (macOS: \
             `brew install openjpeg pkg-config`; Ubuntu 24.04 and Debian 12 ship 2.5.0, so build \
             {REQUIRED_MAJOR}.{MIN_MINOR}.{MIN_PATCH} from source there), or set \
             {ENV_PREFIX}_LIB_DIR and {ENV_PREFIX}_INCLUDE_DIR"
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
