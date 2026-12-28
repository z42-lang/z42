use super::*;

#[test]
fn mount_read_and_write_ops() {
    let fs = MemoryFs::new();
    fs.mount("/libs/a.zpkg", vec![1, 2, 3]);
    assert_eq!(fs.read("/libs/a.zpkg").unwrap(), vec![1, 2, 3]);
    assert_eq!(fs.file_len("/libs/a.zpkg").unwrap(), 3);
    assert_eq!(fs.read("/libs/none").unwrap_err().kind(), ErrorKind::NotFound);

    fs.write("/out/r.txt", b"hi").unwrap();
    fs.append("/out/r.txt", b"!").unwrap();
    assert_eq!(fs.read_to_string("/out/r.txt").unwrap(), "hi!");
    fs.write("/bad", &[0xff]).unwrap();
    assert_eq!(fs.read_to_string("/bad").unwrap_err().kind(), ErrorKind::InvalidData);

    fs.copy("/out/r.txt", "/out/s.txt").unwrap();
    fs.rename("/out/s.txt", "/out/t.txt").unwrap();
    assert!(!fs.exists("/out/s.txt") && fs.exists("/out/t.txt"));
    fs.write_atomic("/out/t.txt", b"new").unwrap();
    assert_eq!(fs.read("/out/t.txt").unwrap(), b"new");
    fs.remove_file("/out/t.txt").unwrap();
    assert!(!fs.exists("/out/t.txt"));
    assert_eq!(fs.modified_ms("/out/r.txt").unwrap(), 0, "no mtime in memory");
}

#[test]
fn directories_are_derived_from_file_prefixes() {
    let fs = MemoryFs::new();
    fs.mount("/libs/a.zpkg", Vec::new());
    fs.mount("/libs/b.zpkg", Vec::new());
    fs.mount("/libs/sub/c.zbc", Vec::new());
    fs.mount("/libs/sub/d.zbc", Vec::new());
    fs.mount("/libs-backup.zpkg", Vec::new());
    assert!(fs.is_dir("/libs") && fs.is_dir("/libs/") && fs.is_dir("/libs/sub"));
    assert!(!fs.is_dir("/libs/a.zpkg") && !fs.is_dir("/nope"));
    fs.create_dir_all("/empty").unwrap();
    assert!(!fs.is_dir("/empty"), "a directory with no file under it does not exist");

    let mut names = fs.read_dir("/libs").unwrap();
    names.sort();
    assert_eq!(names, vec!["a.zpkg", "b.zpkg", "sub"], "direct children only");
    assert_eq!(fs.glob("/libs/", "*.zpkg").unwrap(), vec!["/libs/a.zpkg", "/libs/b.zpkg"]);
    assert_eq!(fs.glob("/libs", "*sub").unwrap(), vec!["/libs/sub"]);

    let error = fs.remove_dir("/libs/sub", false).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::DirectoryNotEmpty);
    assert!(fs.exists("/libs/sub/c.zbc"));

    fs.remove_dir("/libs/sub", true).unwrap();
    assert!(!fs.exists("/libs/sub/c.zbc") && fs.exists("/libs/a.zpkg"));
    fs.remove_dir("/libs", true).unwrap();
    assert!(fs.exists("/libs-backup.zpkg"));
}

#[test]
fn relative_and_absolute_roots_are_distinct() {
    let fs = MemoryFs::new();
    fs.mount("/abs/a", Vec::new());
    fs.mount("rel/a", Vec::new());
    assert_eq!(fs.read_dir("/").unwrap(), vec!["abs"]);
    assert_eq!(fs.read_dir("").unwrap(), vec!["rel"]);
}

#[cfg(windows)]
#[test]
fn windows_paths_and_mounts_share_keys() {
    let fs = MemoryFs::new();
    fs.mount("/app/main.zpkg", vec![1]);
    fs.append(r"\app\main.zpkg", &[2]).unwrap();
    fs.rename(r"\app\main.zpkg", "/app/main.zpkg").unwrap();
    assert_eq!(fs.read("/app/main.zpkg").unwrap(), vec![1, 2]);
    assert_eq!(fs.file_len(r"\app\main.zpkg").unwrap(), 2);
    assert!(fs.exists(r"\app\main.zpkg"));
    assert!(fs.is_dir(r"\app\"));
    assert_eq!(fs.glob(r"\app\", "*.zpkg").unwrap(), vec!["/app/main.zpkg"]);
    fs.remove_dir(r"\app\", true).unwrap();
    assert!(!fs.exists("/app/main.zpkg"));
}

#[test]
fn instances_do_not_share_files() {
    let a = MemoryFs::new();
    let b = MemoryFs::new();
    a.mount("/x", b"a".to_vec());
    assert!(a.exists("/x"));
    assert!(!b.exists("/x"));
    assert!(a.local_path("/x").is_none(), "a virtual file system has no local paths");
}

#[test]
fn explicit_directories_survive_file_removal_and_respect_component_boundaries() {
    let fs = MemoryFs::with_directories();
    fs.create_dir_all("/tmp/a/empty/").unwrap();
    fs.create_dir_all("/tmp/a/empty").unwrap();
    fs.create_dir_all("/tmp/ab").unwrap();
    fs.create_dir_all("tmp/a").unwrap();
    assert!(fs.is_dir("/tmp/a/empty"));
    assert!(!fs.exists("/tmp/a/empty"));
    assert!(fs.read_dir("/tmp/a/empty").unwrap().is_empty());
    assert_eq!(fs.read_dir("/tmp").unwrap(), ["a", "ab"]);
    assert_eq!(fs.glob("/tmp/a", "*").unwrap(), ["/tmp/a/empty"]);
    assert_eq!(fs.remove_dir("/tmp/a", false).unwrap_err().kind(), ErrorKind::DirectoryNotEmpty);
    fs.write("/tmp/a/empty/f", b"data").unwrap();
    fs.remove_file("/tmp/a/empty/f").unwrap();
    assert!(fs.is_dir("/tmp/a/empty"));
    fs.remove_dir("/tmp/a/empty", false).unwrap();
    assert!(fs.is_dir("/tmp/a"));
    fs.create_dir_all("/tmp/a/child").unwrap();
    fs.mount("/tmp/a/data", vec![1]);
    fs.remove_dir("/tmp/a/", true).unwrap();
    assert!(!fs.is_dir("/tmp/a") && !fs.is_dir("/tmp/a/child"));
    assert!(!fs.exists("/tmp/a/data"));
    assert!(fs.is_dir("/tmp/ab") && fs.is_dir("tmp/a"));
    assert_eq!(fs.remove_dir("/tmp/a", true).unwrap_err().kind(), ErrorKind::NotFound);
}

#[test]
fn explicit_directories_do_not_alias_files() {
    let fs = MemoryFs::with_directories();
    fs.mount("/data/file", vec![1]);
    fs.create_dir_all("/out").unwrap();
    assert!(fs.create_dir_all("/data/file/child").is_err());
    assert!(fs.create_dir_all("/data/file").is_err());
    assert!(fs.write("/data", b"").is_err());
    assert!(fs.write("/out", b"").is_err());
    assert!(fs.append("/out", b"").is_err());
    assert!(fs.copy("/data/file", "/out").is_err());
    assert!(fs.rename("/data/file", "/out").is_err());
    assert_eq!(fs.read("/data/file").unwrap(), [1]);
}

#[test]
fn web_missing_paths_fail_without_creating_implicit_parents() {
    let fs = MemoryFs::with_directories();
    fs.write("/tmp/src", b"ok").unwrap();
    let dst = "/missing/file";
    for result in [
        fs.write(dst, b"x"), fs.append(dst, b"x"), fs.write_atomic(dst, b"x"),
        fs.copy("/tmp/src", dst), fs.rename("/tmp/src", dst), fs.remove_file(dst),
    ] {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::NotFound);
    }
    assert_eq!(fs.modified_ms(dst).unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(fs.read_dir("/missing").unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(fs.read("/tmp").unwrap_err().kind(), ErrorKind::IsADirectory);
    assert_eq!(fs.read_dir("/tmp/src").unwrap_err().kind(), ErrorKind::NotADirectory);
    assert_eq!(fs.read("/tmp/src").unwrap(), b"ok");
    assert!(!fs.exists(dst));
}

#[test]
fn host_assets_keep_implicit_prefixes_and_mount_only_stores_stay_flat() {
    let web = MemoryFs::with_directories();
    web.write_asset("bundle/libs/core", b"pkg").unwrap();
    web.write("bundle/libs/next", b"sibling").unwrap();
    assert_eq!(web.read_dir("bundle/libs").unwrap(), ["core", "next"]);
    assert_eq!(web.write_asset("bundle", b"").unwrap_err().kind(), ErrorKind::IsADirectory);
    let flat = MemoryFs::new();
    flat.remove_file("absent").unwrap();
    assert_eq!(flat.modified_ms("absent").unwrap(), 0);
    assert!(flat.read_dir("absent").unwrap().is_empty());
}
