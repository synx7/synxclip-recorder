use super::*;
use std::{io::Write, os::windows::process::CommandExt, path::PathBuf, process::Command};

#[test]
fn opt_out_allows_manual_checks_and_enabled_launches_check_automatically() {
    for automatic in [false, true] {
        let (control, worker) = channel(automatic);
        let (tx, rx) = mpsc::channel();
        let _guard = worker.spawn(
            Duration::ZERO,
            move |s| tx.send(s).unwrap(),
            |cancelled, _| {
                assert!(!cancelled());
                Ok(Status::Current)
            },
        );
        if !automatic {
            assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
            control.manual();
        }
        let status = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(status(), Status::Checking);
        assert_eq!(status(), Status::Current);
        control.set(false);
        assert_eq!(status(), Status::Idle);
        control.set(true);
        assert_eq!(status(), Status::Checking);
        assert_eq!(status(), Status::Current);
    }
}

#[test]
fn disabling_checks_cancels_pending_automatic_work() {
    let (control, worker) = channel(true);
    let (tx, rx) = mpsc::channel();
    let _guard = worker.spawn(
        Duration::ZERO,
        move |s| tx.send(s).unwrap(),
        |cancelled, _| {
            while !cancelled() {
                thread::sleep(Duration::from_millis(2));
            }
            Err(CANCELLED)
        },
    );
    let status = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(status(), Status::Checking);
    control.set(false);
    assert_eq!(status(), Status::Failed(CANCELLED));
    assert_eq!(status(), Status::Idle);
}

fn release() -> Release {
    Release {
        tag_name: "v0.1.10".into(),
        draft: false,
        prerelease: false,
        assets: vec![Asset {
            name: "synxclip.exe".into(),
            id: 1,
            state: "uploaded".into(),
            size: 40000000,
            digest: Some(format!("sha256:{}", "a".repeat(64))),
        }],
    }
}
#[test]
fn stable_numeric_versions_only() {
    let mut r = release();
    assert_eq!(r.newer([0, 1, 9]).unwrap().unwrap().0, [0, 1, 10]);
    for current in [[0, 1, 10], [0, 2, 0], [1, 0, 0]] {
        assert!(r.newer(current).unwrap().is_none());
    }
    r.draft = true;
    assert!(r.newer([0; 3]).unwrap().is_none());
    r.draft = false;
    r.prerelease = true;
    assert!(r.newer([0; 3]).unwrap().is_none());
    r.prerelease = false;
    for tag in [
        "v0.1.11-beta",
        "0.1.11",
        "v01.1.1",
        "v1.0",
        "v2.0.0.0",
        "v65536.0.0",
        "v1.2.+3",
    ] {
        r.tag_name = tag.into();
        assert!(r.newer([0; 3]).is_err());
    }
}
#[test]
fn refuses_missing_ambiguous_or_unverified_assets() {
    let mut r = release();
    r.assets.push(release().assets.pop().unwrap());
    assert!(r.newer([0; 3]).is_err());
    r.assets.pop();
    r.assets[0].size = 129 << 20;
    assert!(r.newer([0; 3]).is_err());
    r.assets[0].size = 123;
    r.assets[0].digest = None;
    assert!(r.newer([0; 3]).is_err());
    r.assets[0].digest = Some(format!("sha256:{}", "z".repeat(64)));
    assert!(r.newer([0; 3]).is_err());
    r.assets.clear();
    assert!(r.newer([0; 3]).is_err());
}
#[test]
fn corrupt_download_is_removed_and_original_untouched() {
    let dir = env::temp_dir().join(format!("synxclip-bad-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let exe = dir.join("synxclip.exe");
    fs::write(&exe, b"original").unwrap();
    let (stage, mut f) = install::Stage::new(&exe).unwrap();
    f.write_all(b"broken").unwrap();
    drop(f);
    assert!(stage.verify([1, 0, 0], &"0".repeat(64)).is_err());
    drop(stage);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert_eq!(fs::read(&exe).unwrap(), b"original");
    fs::remove_file(exe).unwrap();
    fs::remove_dir(dir).unwrap();
}

// Optional integration test. Only use a trusted older local synxclip build.
// The downloaded asset is verified and installed in a scratch directory, never run.
#[test]
#[ignore = "requires SYNXCLIP_TEST_OLD_EXE, public GitHub release and internet access"]
fn github_upgrade_of_running_copy() {
    let Some(old) = env::var_os("SYNXCLIP_TEST_OLD_EXE") else {
        return;
    };
    let old = PathBuf::from(old);
    let current = install::identity(&old).expect("old build");
    let dir = env::current_dir()
        .unwrap()
        .join(format!("target/upgrade-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let exe = dir.join("synxclip.exe");
    let peer = dir.join("desktop.exe");
    fs::copy(&old, &exe).unwrap();
    fs::copy(&old, &peer).unwrap();
    let r: Release =
        serde_json::from_slice(&api(None, 1024 * 1024, Vec::new(), &|| false).unwrap()).unwrap();
    let (next, asset, hash) = r
        .newer(current)
        .unwrap()
        .expect("release still propagating");
    let sig = api(Some(r.signature().unwrap()), 384, Vec::new(), &|| false).unwrap();
    authenticate(hash, &sig).unwrap();
    let (stage, file) = install::Stage::new(&exe).unwrap();
    api(Some(asset.id), asset.size, file, &|| false)
        .unwrap()
        .sync_all()
        .unwrap();
    assert!(stage.verify(current, hash).is_err());
    stage.verify(next, hash).unwrap();
    let mut child = Command::new(&exe)
        .arg("--check-lifecycle")
        .creation_flags(0x08000000)
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(300));
    let result = stage.install(&exe, current, &dir, Some(&peer), hash);
    let alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    assert!(alive && result.unwrap());
    assert_eq!(install::identity(&exe), Some(next));
    assert_eq!(install::identity(&peer), Some(next));
    assert_eq!(
        install::identity(&dir.join("previous.exe.bak")),
        Some(current)
    );
    eprintln!(
        "Verified running upgrade {current:?} -> {next:?} with matching second copy and backup"
    );
    for name in ["synxclip.exe", "desktop.exe", "previous.exe.bak"] {
        fs::remove_file(dir.join(name)).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

#[test]
fn public_download_respects_cancellation_before_network_access() {
    assert_eq!(
        api(None, 1024, Vec::new(), &|| true).unwrap_err(),
        CANCELLED
    );
}

#[test]
fn rejects_missing_or_invalid_signatures() {
    let mut r = release();
    assert!(r.signature().is_err());
    r.assets[0].name = "synxclip.exe.sig".into();
    assert!(r.signature().is_err());
    r.assets[0].size = 384;
    assert_eq!(r.signature(), Ok(1));
    for size in [0, 383, 384, 385] {
        assert!(authenticate(&"a".repeat(64), &vec![0; size]).is_err());
    }
}
#[test]
#[ignore = "requires SYNXCLIP_SIGNED_EXE and adjacent .sig"]
fn signed_build_and_tampering() {
    use sha2::{Digest, Sha256};
    let path = PathBuf::from(env::var_os("SYNXCLIP_SIGNED_EXE").unwrap());
    assert_eq!(install::identity(&path), version(env!("CARGO_PKG_VERSION")));
    let mut data = fs::read(&path).unwrap();
    let mut sig = fs::read(path.with_extension("exe.sig")).unwrap();
    let hash = Sha256::digest(&data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    authenticate(&hash, &sig).unwrap();
    data[100] ^= 1;
    assert!(
        authenticate(
            &Sha256::digest(&data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            &sig
        )
        .is_err()
    );
    sig[0] ^= 1;
    assert!(authenticate(&hash, &sig).is_err());
}

#[test]
#[ignore = "requires SYNXCLIP_SIGNED_EXE and SYNXCLIP_TEST_OLD_EXE"]
fn locked_backup_and_missing_mirror_preserve_original() {
    use std::os::windows::fs::OpenOptionsExt;
    let old = PathBuf::from(env::var_os("SYNXCLIP_TEST_OLD_EXE").unwrap());
    let new = PathBuf::from(env::var_os("SYNXCLIP_SIGNED_EXE").unwrap());
    let dir = env::current_dir()
        .unwrap()
        .join(format!("target/locked-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let exe = dir.join("synxclip.exe");
    let backup = dir.join("previous.exe.bak");
    fs::copy(&old, &exe).unwrap();
    let lock = fs::File::options()
        .write(true)
        .share_mode(0)
        .create_new(true)
        .open(&backup)
        .unwrap();
    let hash = install::digest(&new).unwrap();
    authenticate(&hash, &fs::read(new.with_extension("exe.sig")).unwrap()).unwrap();
    let (stage, mut file) = install::Stage::new(&exe).unwrap();
    std::io::copy(&mut fs::File::open(&new).unwrap(), &mut file).unwrap();
    drop(file);
    stage
        .verify(install::identity(&new).unwrap(), &hash)
        .unwrap();
    let previous = install::identity(&old).unwrap();
    let synced = stage
        .install(&exe, previous, &dir, Some(&dir.join("missing.exe")), &hash)
        .unwrap();
    assert!(!synced);
    drop(lock);
    assert_eq!(install::digest(&exe).unwrap(), hash);
    assert_eq!(fs::metadata(backup).unwrap().len(), 0);
    assert!(
        fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| install::identity(&e.path()) == Some(previous))
    );
    fs::remove_dir_all(dir).unwrap();
}
