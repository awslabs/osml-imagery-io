//! Tests for the build script's version guard and link resolution, run against
//! fake `opj_config.h` headers and `.pc` files. The build script is included as
//! a module, so no build is run.

#[path = "../build.rs"]
#[allow(dead_code)]
mod build_script;

use build_script::{
    check_version, header_version, parse_version, pc_file_version, resolve, Settings, Version,
};
use std::path::Path;

fn write_header(dir: &Path, major: u32, minor: u32, build: u32) {
    std::fs::write(
        dir.join("opj_config.h"),
        format!(
            "#ifndef OPJ_CONFIG_H_INCLUDED\n#define OPJ_CONFIG_H_INCLUDED\n\
             #define OPJ_VERSION_MAJOR {major}\n#define OPJ_VERSION_MINOR {minor}\n\
             #define OPJ_VERSION_BUILD {build}\n#endif\n"
        ),
    )
    .unwrap();
}

fn write_pc(lib_dir: &Path, version: &str) {
    let pc_dir = lib_dir.join("pkgconfig");
    std::fs::create_dir_all(&pc_dir).unwrap();
    std::fs::write(
        pc_dir.join("libopenjp2.pc"),
        format!("prefix=/x\nName: openjp2\nVersion: {version}\nLibs: -lopenjp2\n"),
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
    assert_eq!(parse_version("2.5.3"), Some(v(2, 5, 3)));
    assert_eq!(parse_version("2.5"), Some(v(2, 5, 0)));
    assert_eq!(parse_version(" 2.6.0rc1 \n"), Some(v(2, 6, 0)));
    assert_eq!(parse_version("two"), None);
}

#[test]
fn guard_accepts_pinned_major_from_the_minimum() {
    assert!(check_version(v(2, 5, 3), "t").is_ok());
    assert!(check_version(v(2, 5, 4), "t").is_ok());
    assert!(check_version(v(2, 6, 0), "t").is_ok());
    assert!(check_version(v(2, 9, 0), "t").is_ok());
}

#[test]
fn guard_rejects_older_releases_and_other_majors() {
    for bad in [v(2, 5, 0), v(2, 5, 2), v(2, 4, 9), v(1, 9, 9), v(3, 0, 0)] {
        let err = check_version(bad, "source").unwrap_err();
        assert!(err.contains(&bad.to_string()), "{err}");
        assert!(err.contains("requires OpenJPEG 2.5.3 or newer"), "{err}");
    }
}

#[test]
fn reads_header_version() {
    let dir = tempfile::tempdir().unwrap();
    write_header(dir.path(), 2, 5, 3);
    assert_eq!(header_version(dir.path()).unwrap(), v(2, 5, 3));
}

#[test]
fn missing_header_names_the_variable() {
    let dir = tempfile::tempdir().unwrap();
    let err = header_version(dir.path()).unwrap_err();
    assert!(err.contains("OSML_OPENJPEG_SYS_INCLUDE_DIR"), "{err}");
}

#[test]
fn reads_pc_file_version() {
    let dir = tempfile::tempdir().unwrap();
    write_pc(dir.path(), "2.5.4");
    assert_eq!(
        pc_file_version(&dir.path().join("pkgconfig/libopenjp2.pc")).unwrap(),
        v(2, 5, 4)
    );
}

#[test]
fn lib_dir_with_old_header_fails() {
    let lib = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    write_header(inc.path(), 2, 4, 0);
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        include_dir: Some(inc.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("found OpenJPEG 2.4.0"), "{err}");
}

#[test]
fn lib_dir_with_wrong_major_pc_file_fails() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "3.0.0");
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("found OpenJPEG 3.0.0"), "{err}");
}

#[test]
fn lib_dir_without_version_source_fails() {
    let lib = tempfile::tempdir().unwrap();
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("OSML_OPENJPEG_SYS_INCLUDE_DIR"), "{err}");
}

#[test]
fn lib_dir_dynamic_links_dylib() {
    let lib = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    write_header(inc.path(), 2, 5, 3);
    let settings = Settings {
        lib_dir: Some(lib.path().into()),
        include_dir: Some(inc.path().into()),
        ..Settings::default()
    };
    let link = resolve(&settings).unwrap();
    assert_eq!(link.libs, ["dylib=openjp2"]);
    assert_eq!(link.search_dirs, [lib.path()]);
    assert_eq!(link.include_dir.as_deref(), Some(inc.path()));
    assert_eq!(link.version, v(2, 5, 3));
}

#[test]
fn static_requires_lib_dir() {
    let settings = Settings {
        static_link: true,
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("requires OSML_OPENJPEG_SYS_LIB_DIR"), "{err}");
}

#[test]
fn static_requires_the_archive() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "2.5.3");
    let settings = Settings {
        static_link: true,
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("libopenjp2.a does not exist"), "{err}");
}

#[test]
fn static_links_the_archive() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "2.5.3");
    std::fs::write(lib.path().join("libopenjp2.a"), b"!<arch>\n").unwrap();
    let settings = Settings {
        static_link: true,
        lib_dir: Some(lib.path().into()),
        ..Settings::default()
    };
    assert_eq!(resolve(&settings).unwrap().libs, ["static=openjp2"]);
}

#[test]
fn settings_read_the_switches() {
    let env = |name: &str| match name {
        "OSML_OPENJPEG_SYS_STATIC" => Some("1".to_string()),
        "OSML_OPENJPEG_SYS_LIB_DIR" => Some("/l".to_string()),
        "OSML_OPENJPEG_SYS_INCLUDE_DIR" => Some(String::new()),
        _ => None,
    };
    let s = Settings::from_env(env);
    assert!(s.static_link);
    assert_eq!(s.lib_dir.as_deref(), Some(Path::new("/l")));
    assert_eq!(s.include_dir, None, "an empty variable counts as unset");

    let s = Settings::from_env(|n| (n == "OSML_OPENJPEG_SYS_STATIC").then(|| "0".to_string()));
    assert!(!s.static_link);
}
