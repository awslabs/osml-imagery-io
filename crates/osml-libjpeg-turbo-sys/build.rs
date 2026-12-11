//! Finds libjpeg-turbo (`libturbojpeg` and `libjpeg`) and links both.
//!
//! This crate never compiles C. The libraries come from the system:
//!
//! | Variable | Effect |
//! |---|---|
//! | *(none)* | pkg-config `libturbojpeg` and `libjpeg`, linked dynamically |
//! | `OSML_LIBJPEG_TURBO_SYS_LIB_DIR` | Link from this directory instead; pkg-config is not consulted |
//! | `OSML_LIBJPEG_TURBO_SYS_INCLUDE_DIR` | The directory holding `turbojpeg.h`, `jpeglib.h`, and `jconfig.h`; its version macro is what the version guard reads |
//! | `OSML_LIBJPEG_TURBO_SYS_STATIC=1` | Link `libturbojpeg.a` and `libjpeg.a` statically; requires `_LIB_DIR` |
//!
//! **One owner of libjpeg.** This crate links both the TurboJPEG API and the
//! libjpeg API (including the 12-bit `jpeg12_*` entry points, which
//! libjpeg-turbo 3 builds into the same library), so a crate that needs
//! libjpeg — `osml-libtiff-sys` — depends on this one instead of linking its
//! own copy.
//!
//! **Version guard.** The committed declarations were generated from
//! libjpeg-turbo 3.1 headers, so the found library must be major 3, minor ≥ 1.
//! The version comes from `_INCLUDE_DIR/jconfig.h` (`LIBJPEG_TURBO_VERSION`)
//! when set, otherwise from `_LIB_DIR/pkgconfig/libturbojpeg.pc` (read as a
//! file) in `_LIB_DIR` mode, or from `pkg-config --modversion` of both
//! libraries. A build that cannot determine the version fails rather than
//! linking against a layout the declarations do not match.
//!
//! Metadata for dependents (`links = "osml_turbojpeg"`):
//! `DEP_OSML_TURBOJPEG_VERSION`, `DEP_OSML_TURBOJPEG_STATIC` (`1` or `0`), and,
//! when known, `DEP_OSML_TURBOJPEG_INCLUDE` and `DEP_OSML_TURBOJPEG_LIB_DIR`.
//!
//! The functions are `pub` so `tests/version_guard.rs` can include this file
//! as a module and test the guard without running a build.

use std::path::{Path, PathBuf};
use std::process::Command;

pub const ENV_PREFIX: &str = "OSML_LIBJPEG_TURBO_SYS";
/// `(library name, pkg-config name)`, in link order: TurboJPEG calls into
/// libjpeg, so it comes first.
pub const LIBS: [(&str, &str); 2] = [("turbojpeg", "libturbojpeg"), ("jpeg", "libjpeg")];
pub const VERSION_HEADER: &str = "jconfig.h";
pub const VERSION_MACRO: &str = "LIBJPEG_TURBO_VERSION";
pub const REQUIRED_MAJOR: u32 = 3;
pub const MIN_MINOR: u32 = 1;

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
            eprintln!("error: osml-libjpeg-turbo-sys: {msg}");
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

/// Parses `3.1` or `3.1.0` (any suffix after the patch number is ignored).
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

/// Reads `LIBJPEG_TURBO_VERSION` (a dotted version, e.g. `3.1.0`) from
/// `<include_dir>/jconfig.h`.
pub fn header_version(include_dir: &Path) -> Result<Version, String> {
    let header = include_dir.join(VERSION_HEADER);
    let text = std::fs::read_to_string(&header).map_err(|e| {
        format!(
            "cannot read {} ({e}); {ENV_PREFIX}_INCLUDE_DIR must be the directory holding \
             turbojpeg.h, jpeglib.h, and {VERSION_HEADER} (e.g. <prefix>/include)",
            header.display()
        )
    })?;
    text.lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("#define") && words.next() == Some(VERSION_MACRO))
                .then(|| parse_version(words.next()?))
                .flatten()
        })
        .ok_or_else(|| {
            format!(
                "{} does not define {VERSION_MACRO} (is this libjpeg-turbo?)",
                header.display()
            )
        })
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
        "found libjpeg-turbo {version} ({source}), but these bindings were generated for \
         libjpeg-turbo {REQUIRED_MAJOR}.x with x >= {MIN_MINOR} (the 12-bit libjpeg API \
         first ships in 3.0). Install libjpeg-turbo {REQUIRED_MAJOR}.{MIN_MINOR} or newer \
         within major {REQUIRED_MAJOR}, or point {ENV_PREFIX}_LIB_DIR / \
         {ENV_PREFIX}_INCLUDE_DIR at one"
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
    /// `rustc-link-lib` values, e.g. `static=turbojpeg`.
    pub libs: Vec<String>,
    pub include_dir: Option<PathBuf>,
    /// The `_LIB_DIR` the libraries came from, when set.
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
    match &settings.lib_dir {
        Some(lib_dir) => resolve_lib_dir(settings, lib_dir),
        None if settings.static_link => Err(format!(
            "{ENV_PREFIX}_STATIC=1 requires {ENV_PREFIX}_LIB_DIR, the directory holding \
             the static {} and {} archives (pkg-config is not consulted for static builds)",
            static_archive_name(LIBS[0].0, settings.msvc),
            static_archive_name(LIBS[1].0, settings.msvc)
        )),
        None => resolve_pkg_config(settings),
    }
}

/// The link name of a static archive: libjpeg-turbo's MSVC build names its
/// static libraries `turbojpeg-static.lib` and `jpeg-static.lib`, since the
/// plain names are the DLL import libraries.
fn static_link_name(lib: &str, msvc: bool) -> String {
    if msvc {
        format!("{lib}-static")
    } else {
        lib.to_string()
    }
}

fn static_archive_name(lib: &str, msvc: bool) -> String {
    if msvc {
        format!("{}.lib", static_link_name(lib, msvc))
    } else {
        format!("lib{lib}.a")
    }
}

fn resolve_lib_dir(settings: &Settings, lib_dir: &Path) -> Result<Link, String> {
    if settings.static_link {
        for (lib, _) in LIBS {
            let archive = lib_dir.join(static_archive_name(lib, settings.msvc));
            if !archive.is_file() {
                return Err(format!(
                    "{ENV_PREFIX}_STATIC=1 but {} does not exist",
                    archive.display()
                ));
            }
        }
    }

    let version = match &settings.include_dir {
        Some(dir) => {
            let v = header_version(dir)?;
            check_version(v, &format!("{}", dir.join(VERSION_HEADER).display()))?;
            v
        }
        None => {
            let pc_file = lib_dir.join("pkgconfig").join(format!("{}.pc", LIBS[0].1));
            if !pc_file.is_file() {
                return Err(format!(
                    "cannot determine the libjpeg-turbo version in {}: set \
                     {ENV_PREFIX}_INCLUDE_DIR to the directory holding {VERSION_HEADER}",
                    lib_dir.display()
                ));
            }
            let v = pc_file_version(&pc_file)?;
            check_version(v, &format!("{}", pc_file.display()))?;
            v
        }
    };

    let libs = LIBS
        .iter()
        .map(|(lib, _)| {
            if settings.static_link {
                format!("static={}", static_link_name(lib, settings.msvc))
            } else {
                format!("dylib={lib}")
            }
        })
        .collect();
    Ok(Link {
        search_dirs: vec![lib_dir.to_path_buf()],
        libs,
        include_dir: settings.include_dir.clone(),
        lib_dir: Some(lib_dir.to_path_buf()),
        version,
    })
}

fn resolve_pkg_config(settings: &Settings) -> Result<Link, String> {
    let header = match &settings.include_dir {
        Some(dir) => Some((
            header_version(dir)?,
            format!("{}", dir.join(VERSION_HEADER).display()),
        )),
        None => None,
    };

    let mut version = None;
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let mut libs: Vec<String> = Vec::new();
    for (_, pc_name) in LIBS {
        let (v, source) = match &header {
            Some((v, source)) => (*v, source.clone()),
            None => {
                let modversion = pkg_config(pc_name, &["--modversion"])?;
                let v = parse_version(&modversion).ok_or_else(|| {
                    format!("pkg-config reported an unparsable {pc_name} version {modversion:?}")
                })?;
                (v, format!("pkg-config {pc_name}"))
            }
        };
        check_version(v, &source)?;
        version.get_or_insert(v);

        for dir in pkg_config(pc_name, &["--libs-only-L"])?
            .split_whitespace()
            .filter_map(|f| f.strip_prefix("-L"))
            .map(PathBuf::from)
        {
            if !search_dirs.contains(&dir) {
                search_dirs.push(dir);
            }
        }
        let named: Vec<String> = pkg_config(pc_name, &["--libs-only-l"])?
            .split_whitespace()
            .filter_map(|f| f.strip_prefix("-l"))
            .map(|name| format!("dylib={name}"))
            .collect();
        if named.is_empty() {
            return Err(format!("pkg-config --libs {pc_name} names no library"));
        }
        for lib in named {
            if !libs.contains(&lib) {
                libs.push(lib);
            }
        }
    }

    let include_dir = settings.include_dir.clone().or_else(|| {
        pkg_config(LIBS[0].1, &["--cflags-only-I"])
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
        version: version.expect("LIBS is not empty"),
    })
}

fn pkg_config(pc_name: &str, args: &[&str]) -> Result<String, String> {
    let program = std::env::var("PKG_CONFIG").unwrap_or_else(|_| "pkg-config".into());
    let not_found = |detail: String| {
        format!(
            "could not find {pc_name} with pkg-config ({detail}). Install the libjpeg-turbo \
             {REQUIRED_MAJOR}.{MIN_MINOR}+ development package and pkg-config (macOS: `brew install \
             jpeg-turbo pkg-config`; Debian/Ubuntu ship 2.x, so build {REQUIRED_MAJOR}.{MIN_MINOR} \
             from source), or set {ENV_PREFIX}_LIB_DIR and {ENV_PREFIX}_INCLUDE_DIR"
        )
    };
    let output = Command::new(&program)
        .args(args)
        .arg(pc_name)
        .output()
        .map_err(|e| not_found(format!("cannot run `{program}`: {e}")))?;
    if !output.status.success() {
        return Err(not_found(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
