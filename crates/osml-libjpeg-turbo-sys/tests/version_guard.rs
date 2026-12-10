//! Tests for the build script's version guard and link resolution, run against
//! fake `jconfig.h` headers and `.pc` files. The build script is included as a
//! module, so no build is run.

#[path = "../build.rs"]
#[allow(dead_code)]
mod build_script;

use build_script::{
    check_version, header_version, parse_version, pc_file_version, resolve, Settings, Version,
};
use std::path::Path;

fn write_header(dir: &Path, version: &str) {
    std::fs::write(
        dir.join("jconfig.h"),
        format!(
            "#define JPEG_LIB_VERSION  80\n\n/* libjpeg-turbo version */\n\
             #define LIBJPEG_TURBO_VERSION  {version}\n\
             #define LIBJPEG_TURBO_VERSION_NUMBER  3001000\n"
        ),
    )
    .unwrap();
}

fn write_pc(lib_dir: &Path, name: &str, version: &str) {
    let pc_dir = lib_dir.join("pkgconfig");
    std::fs::create_dir_all(&pc_dir).unwrap();
    std::fs::write(
        pc_dir.join(format!("{name}.pc")),
        format!("prefix=/x\nName: {name}\nVersion: {version}\nLibs: -l{name}\n"),
    )
    .unwrap();
}

fn v(major: u32, minor: u32, patch: u32) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}

#[test]
fn parses_versions() {
    assert_eq!(parse_version("3.1.0"), Some(v(3, 1, 0)));
    assert_eq!(parse_version("3.1"), Some(v(3, 1, 0)));
    assert_eq!(parse_version(" 3.2.0beta1 \n"), Some(v(3, 2, 0)));
    assert_eq!(parse_version("three"), None);
}

#[test]
fn guard_accepts_pinned_major_with_newer_minor() {
    assert!(check_version(v(3, 1, 0), "t").is_ok());
    assert!(check_version(v(3, 1, 2), "t").is_ok());
    assert!(check_version(v(3, 9, 0), "t").is_ok());
}

#[test]
fn guard_rejects_older_minor_and_other_majors() {
    for bad in [v(3, 0, 4), v(2, 1, 5), v(4, 0, 0)] {
        let err = check_version(bad, "source").unwrap_err();
        assert!(err.contains(&bad.to_string()), "{err}");
        assert!(err.contains("3.x with x >= 1"), "{err}");
    }
}

#[test]
fn reads_header_version() {
    let dir = tempfile::tempdir().unwrap();
    write_header(dir.path(), "3.1.0");
    assert_eq!(header_version(dir.path()).unwrap(), v(3, 1, 0));
}

#[test]
fn header_without_turbo_macro_fails() {
    // A plain IJG libjpeg jconfig.h has no LIBJPEG_TURBO_VERSION.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("jconfig.h"),
        "#define JPEG_LIB_VERSION 90\n",
    )
    .unwrap();
    let err = header_version(dir.path()).unwrap_err();
    assert!(err.contains("LIBJPEG_TURBO_VERSION"), "{err}");
}

#[test]
fn missing_header_names_the_variable() {
    let dir = tempfile::tempdir().unwrap();
    let err = header_version(dir.path()).unwrap_err();
    assert!(err.contains("OSML_LIBJPEG_TURBO_SYS_INCLUDE_DIR"), "{err}");
}

#[test]
fn reads_pc_file_version() {
    let dir = tempfile::tempdir().unwrap();
    write_pc(dir.path(), "libturbojpeg", "3.1.2");
    assert_eq!(
        pc_file_version(&dir.path().join("pkgconfig/libturbojpeg.pc")).unwrap(),
        v(3, 1, 2)
    );
}

#[test]
fn lib_dir_with_old_header_fails() {
    let lib = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    write_header(inc.path(), "2.1.5");
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        include_dir: Some(inc.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("found libjpeg-turbo 2.1.5"), "{err}");
}

#[test]
fn lib_dir_with_old_minor_pc_file_fails() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "libturbojpeg", "3.0.4");
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("found libjpeg-turbo 3.0.4"), "{err}");
}

#[test]
fn lib_dir_without_version_source_fails() {
    let lib = tempfile::tempdir().unwrap();
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("OSML_LIBJPEG_TURBO_SYS_INCLUDE_DIR"), "{err}");
}

#[test]
fn lib_dir_dynamic_links_both_libraries() {
    let lib = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    write_header(inc.path(), "3.1.0");
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        include_dir: Some(inc.path().into()),
        ..Settings::default()
    };
    let link = resolve(&settings).unwrap();
    assert_eq!(link.libs, ["dylib=turbojpeg", "dylib=jpeg"]);
    assert_eq!(link.search_dirs, [lib.path()]);
    assert_eq!(link.include_dir.as_deref(), Some(inc.path()));
    assert_eq!(link.lib_dir.as_deref(), Some(lib.path()));
    assert_eq!(link.version, v(3, 1, 0));
}

#[test]
fn static_requires_lib_dir() {
    let settings = Settings {
        static_link: true,
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(
        err.contains("requires OSML_LIBJPEG_TURBO_SYS_LIB_DIR"),
        "{err}"
    );
}

#[test]
fn static_requires_both_archives() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "libturbojpeg", "3.1.0");
    std::fs::write(lib.path().join("libturbojpeg.a"), b"!<arch>\n").unwrap();
    let settings = Settings {
        static_link: true,
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("libjpeg.a does not exist"), "{err}");
}

#[test]
fn static_links_both_archives_turbojpeg_first() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "libturbojpeg", "3.1.0");
    for archive in ["libturbojpeg.a", "libjpeg.a"] {
        std::fs::write(lib.path().join(archive), b"!<arch>\n").unwrap();
    }
    let settings = Settings {
        static_link: true,
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    assert_eq!(
        resolve(&settings).unwrap().libs,
        ["static=turbojpeg", "static=jpeg"]
    );
}

#[test]
fn msvc_static_uses_the_static_archive_names() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "libturbojpeg", "3.1.0");
    for archive in ["turbojpeg-static.lib", "jpeg-static.lib"] {
        std::fs::write(lib.path().join(archive), b"").unwrap();
    }
    let settings = Settings {
        static_link: true,
        lib_dir: Some(lib.path().into()),
        msvc: true,
        ..Settings::default()
    };
    assert_eq!(
        resolve(&settings).unwrap().libs,
        ["static=turbojpeg-static", "static=jpeg-static"]
    );
}

#[test]
fn settings_read_the_switches() {
    let env = |name: &str| match name {
        "OSML_LIBJPEG_TURBO_SYS_STATIC" => Some("1".to_string()),
        "OSML_LIBJPEG_TURBO_SYS_LIB_DIR" => Some("/l".to_string()),
        "OSML_LIBJPEG_TURBO_SYS_INCLUDE_DIR" => Some(String::new()),
        _ => None,
    };
    let s = Settings::from_env(env);
    assert!(s.static_link);
    assert_eq!(s.lib_dir.as_deref(), Some(Path::new("/l")));
    assert_eq!(s.include_dir, None, "an empty variable counts as unset");

    let s = Settings::from_env(|n| (n == "OSML_LIBJPEG_TURBO_SYS_STATIC").then(|| "0".to_string()));
    assert!(!s.static_link);
}
