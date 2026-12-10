//! Tests for the build script's version guard and link resolution, run against
//! fake `tiffvers.h` headers, `.pc` files, and archives. The build script is
//! included as a module, so no build is run.

#[path = "../build.rs"]
#[allow(dead_code)]
mod build_script;

use build_script::{
    check_version, header_version, parse_version, pc_file_version, resolve, Settings, Version,
};
use std::path::{Path, PathBuf};

fn write_header(dir: &Path, major: u32, minor: u32, micro: u32) {
    std::fs::write(
        dir.join("tiffvers.h"),
        format!(
            "#define TIFFLIB_VERSION 20240911\n\
             /* The following defines have been added in 4.5.0 */\n\
             #define TIFFLIB_MAJOR_VERSION {major}\n\
             #define TIFFLIB_MINOR_VERSION {minor}\n\
             #define TIFFLIB_MICRO_VERSION {micro}\n"
        ),
    )
    .unwrap();
}

fn write_pc(lib_dir: &Path, version: &str) {
    let pc_dir = lib_dir.join("pkgconfig");
    std::fs::create_dir_all(&pc_dir).unwrap();
    std::fs::write(
        pc_dir.join("libtiff-4.pc"),
        format!("prefix=/x\nName: libtiff\nVersion: {version}\nLibs: -ltiff\n"),
    )
    .unwrap();
}

fn write_archives(dir: &Path, libs: &[&str]) {
    for lib in libs {
        std::fs::write(dir.join(format!("lib{lib}.a")), b"!<arch>\n").unwrap();
    }
}

fn v(major: u32, minor: u32, patch: u32) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}

fn static_settings(lib_dirs: Vec<PathBuf>, target_os: &str) -> Settings {
    Settings {
        static_link: true,
        lib_dirs,
        target_os: target_os.into(),
        ..Settings::default()
    }
}

#[test]
fn parses_versions() {
    assert_eq!(parse_version("4.7.0"), Some(v(4, 7, 0)));
    assert_eq!(parse_version("4.7"), Some(v(4, 7, 0)));
    assert_eq!(parse_version(" 4.7.1 \n"), Some(v(4, 7, 1)));
    assert_eq!(parse_version("four"), None);
}

#[test]
fn guard_accepts_pinned_major_with_newer_minor() {
    assert!(check_version(v(4, 7, 0), "t").is_ok());
    assert!(check_version(v(4, 7, 1), "t").is_ok());
    assert!(check_version(v(4, 9, 0), "t").is_ok());
}

#[test]
fn guard_rejects_older_minor_and_other_majors() {
    for bad in [v(4, 6, 0), v(4, 5, 1), v(3, 9, 4), v(5, 0, 0)] {
        let err = check_version(bad, "source").unwrap_err();
        assert!(err.contains(&bad.to_string()), "{err}");
        assert!(err.contains("4.x with x >= 7"), "{err}");
    }
}

#[test]
fn reads_header_version() {
    let dir = tempfile::tempdir().unwrap();
    write_header(dir.path(), 4, 7, 0);
    assert_eq!(header_version(dir.path()).unwrap(), v(4, 7, 0));
}

#[test]
fn header_without_version_macros_fails() {
    // libtiff before 4.5 has only TIFFLIB_VERSION (a date).
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("tiffvers.h"),
        "#define TIFFLIB_VERSION 20201219\n",
    )
    .unwrap();
    let err = header_version(dir.path()).unwrap_err();
    assert!(err.contains("TIFFLIB_MAJOR_VERSION"), "{err}");
}

#[test]
fn missing_header_names_the_variable() {
    let dir = tempfile::tempdir().unwrap();
    let err = header_version(dir.path()).unwrap_err();
    assert!(err.contains("OSML_LIBTIFF_SYS_INCLUDE_DIR"), "{err}");
}

#[test]
fn reads_pc_file_version() {
    let dir = tempfile::tempdir().unwrap();
    write_pc(dir.path(), "4.7.1");
    assert_eq!(
        pc_file_version(&dir.path().join("pkgconfig/libtiff-4.pc")).unwrap(),
        v(4, 7, 1)
    );
}

#[test]
fn lib_dir_with_old_header_fails() {
    let lib = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    write_header(inc.path(), 4, 5, 1);
    let settings = Settings {
        lib_dirs: vec![lib.path().into()],
        include_dir: Some(inc.path().into()),
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("found libtiff 4.5.1"), "{err}");
}

#[test]
fn lib_dir_with_old_minor_pc_file_fails() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.6.0");
    let settings = Settings {
        lib_dirs: vec![lib.path().into()],
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("found libtiff 4.6.0"), "{err}");
}

#[test]
fn lib_dir_without_version_source_fails() {
    let lib = tempfile::tempdir().unwrap();
    let settings = Settings {
        lib_dirs: vec![lib.path().into()],
        ..Settings::default()
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("OSML_LIBTIFF_SYS_INCLUDE_DIR"), "{err}");
}

#[test]
fn lib_dir_dynamic_links_libtiff_only() {
    let lib = tempfile::tempdir().unwrap();
    let inc = tempfile::tempdir().unwrap();
    write_header(inc.path(), 4, 7, 0);
    let settings = Settings {
        lib_dirs: vec![lib.path().into()],
        include_dir: Some(inc.path().into()),
        ..Settings::default()
    };
    let link = resolve(&settings).unwrap();
    assert_eq!(link.libs, ["dylib=tiff"]);
    assert_eq!(link.search_dirs, [lib.path()]);
    assert_eq!(link.include_dir.as_deref(), Some(inc.path()));
    assert_eq!(link.lib_dir.as_deref(), Some(lib.path()));
    assert_eq!(link.version, v(4, 7, 0));
}

#[test]
fn static_requires_lib_dir() {
    let settings = static_settings(vec![], "linux");
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("requires OSML_LIBTIFF_SYS_LIB_DIR"), "{err}");
}

#[test]
fn static_requires_libtiff_archive() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.7.0");
    let err = resolve(&static_settings(vec![lib.path().into()], "linux")).unwrap_err();
    assert!(err.contains("libtiff.a is not in"), "{err}");
}

#[test]
fn static_requires_the_codec_archives() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.7.0");
    write_archives(lib.path(), &["tiff", "Lerc", "deflate"]);
    let err = resolve(&static_settings(vec![lib.path().into()], "linux")).unwrap_err();
    assert!(
        err.contains("libzstd.a (which the static libtiff calls)"),
        "{err}"
    );
}

#[test]
fn static_links_dependencies_after_libtiff_in_order() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.7.0");
    write_archives(lib.path(), &["tiff", "Lerc", "zstd", "deflate"]);
    let link = resolve(&static_settings(vec![lib.path().into()], "linux")).unwrap();
    // liblzma and zlib have no archive here, so they come from the system.
    assert_eq!(
        link.libs,
        [
            "static=tiff",
            "static=Lerc",
            "static=zstd",
            "static=deflate",
            "dylib=lzma",
            "dylib=z",
            "dylib=stdc++",
        ]
    );
    assert_eq!(link.search_dirs, [lib.path()]);
}

#[test]
fn static_takes_lzma_and_zlib_archives_when_present() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.7.0");
    write_archives(
        lib.path(),
        &["tiff", "Lerc", "zstd", "deflate", "lzma", "z"],
    );
    let link = resolve(&static_settings(vec![lib.path().into()], "linux")).unwrap();
    assert_eq!(link.libs[4..6], ["static=lzma", "static=z"]);
}

#[test]
fn static_on_macos_links_libcxx_and_corefoundation() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.7.0");
    write_archives(lib.path(), &["tiff", "Lerc", "zstd", "deflate"]);
    let link = resolve(&static_settings(vec![lib.path().into()], "macos")).unwrap();
    assert_eq!(link.libs[6..], ["dylib=c++", "framework=CoreFoundation"]);
}

#[test]
fn static_searches_a_path_list_of_prefixes() {
    // build-static-deps.sh installs each library under its own prefix.
    let root = tempfile::tempdir().unwrap();
    let dirs: Vec<PathBuf> = ["tiff", "lerc", "zstd", "libdeflate"]
        .iter()
        .map(|p| {
            let d = root.path().join(p).join("lib");
            std::fs::create_dir_all(&d).unwrap();
            d
        })
        .collect();
    write_pc(&dirs[0], "4.7.0");
    write_archives(&dirs[0], &["tiff"]);
    write_archives(&dirs[1], &["Lerc"]);
    write_archives(&dirs[2], &["zstd"]);
    write_archives(&dirs[3], &["deflate"]);
    let link = resolve(&static_settings(dirs.clone(), "linux")).unwrap();
    assert_eq!(link.search_dirs, dirs);
    assert_eq!(link.lib_dir.as_deref(), Some(dirs[0].as_path()));
    assert_eq!(link.version, v(4, 7, 0));
}

#[test]
fn static_on_msvc_is_rejected() {
    let lib = tempfile::tempdir().unwrap();
    write_pc(lib.path(), "4.7.0");
    let settings = Settings {
        msvc: true,
        ..static_settings(vec![lib.path().into()], "windows")
    };
    let err = resolve(&settings).unwrap_err();
    assert!(err.contains("not supported on MSVC"), "{err}");
}

#[test]
fn settings_read_the_switches() {
    let list = std::env::join_paths(["/a", "/b"]).unwrap();
    let list = list.to_str().unwrap().to_string();
    let env = |name: &str| match name {
        "OSML_LIBTIFF_SYS_STATIC" => Some("1".to_string()),
        "OSML_LIBTIFF_SYS_LIB_DIR" => Some(list.clone()),
        "OSML_LIBTIFF_SYS_INCLUDE_DIR" => Some(String::new()),
        "CARGO_CFG_TARGET_OS" => Some("linux".to_string()),
        _ => None,
    };
    let s = Settings::from_env(env);
    assert!(s.static_link);
    assert_eq!(s.lib_dirs, [Path::new("/a"), Path::new("/b")]);
    assert_eq!(s.include_dir, None, "an empty variable counts as unset");
    assert_eq!(s.target_os, "linux");

    let s = Settings::from_env(|n| (n == "OSML_LIBTIFF_SYS_STATIC").then(|| "0".to_string()));
    assert!(!s.static_link);
    assert!(s.lib_dirs.is_empty());
}
