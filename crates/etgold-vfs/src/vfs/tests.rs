use super::read::read_references_pak;
use super::*;

#[test]
fn only_asset_reads_reference_a_pak() {
    for path in [
        "maps/oasis.bsp",
        "models/players/hud/head.md3",
        "textures/common/caulk.tga",
        "sound/world/alarm.wav",
        "cgame.mp.x86_64.so",
        "ui_mp_x86.dll",
        "maps/oasis.script",
    ] {
        assert!(read_references_pak(path), "{path} should reference its pak");
    }
    for path in [
        "scripts/common.shader",
        "scripts/oasis.arena",
        "maps/oasis_tc.txt",
        "autoexec.cfg",
        "ui/hud.config",
        "botfiles/bot.bot",
        "ui/main.menu",
        "scripts/oasis.campaign",
        "levelshots/oasis.tga",
        "levelshots/oasis_cc_automap.tga",
        "qagame.mp.x86_64.so",
        "qagame_mp_x86.dll",
    ] {
        assert!(
            !read_references_pak(path),
            "{path} must not reference its pak"
        );
    }
}

#[cfg(unix)]
#[test]
fn walk_loose_dir_skips_symlink_cycles() {
    let dir = std::env::temp_dir().join(format!(
        "etgold-vfs-symlink-cycle-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let sub = dir.join("etmain/a/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(dir.join("etmain/a/ok.txt"), b"ok").unwrap();
    std::os::unix::fs::symlink(dir.join("etmain/a"), sub.join("loop")).unwrap();

    let vfs = Vfs::mount(VfsConfig::new(&dir, &dir, "etmain")).unwrap();
    let files = vfs.list_files_recursive("", None).unwrap();
    assert_eq!(files, vec!["a/ok.txt"]);

    let _ = fs::remove_dir_all(&dir);
}
