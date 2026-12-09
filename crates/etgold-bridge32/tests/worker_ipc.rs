//! End-to-end integration tests spawning the real `etgold-bridge32` worker binary (#241, #247).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use etgold_bridge32::{ProcessBridgeConfig, ProcessBridgeTransport, sha256_file_hex};
use etgold_cgame::{
    BinaryArch, BridgeCGameModule, CGameFrameInput, CGameModule, ClientEngineApi,
    NativeBridgeTrustPolicy, RecordingEngineApi,
};
use etgold_net::{Gamestate, Snapshot, UserCmd};

fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_etgold-bridge32"))
}

#[test]
fn real_worker_subprocess_executes_full_cgame_lifecycle_and_contains_crash() {
    let work_dir =
        std::env::temp_dir().join(format!("etgold_bridge32_lifecycle_{}", std::process::id()));
    std::fs::create_dir_all(&work_dir).unwrap();

    let transport = ProcessBridgeTransport::spawn(&ProcessBridgeConfig {
        worker_binary: worker_bin(),
        mod_name: "etpro".to_owned(),
        module_path: None,
        work_dir: Some(work_dir.clone()),
        enable_sandbox: true,
        trust_policy: NativeBridgeTrustPolicy::Deny,
        user_approved: false,
    })
    .expect("spawn worker");

    let mut module = BridgeCGameModule::new("etpro", transport);
    let mut engine = RecordingEngineApi::default();
    engine.set_cvar("b_hitsounds", "1");

    module.init(&mut engine).expect("init over live stdio IPC");
    assert_eq!(module.worker_arch(), Some(BinaryArch::host()));

    module
        .on_gamestate(&Gamestate::default())
        .expect("on_gamestate");
    module
        .on_configstring(0, r"\gamename\etpro")
        .expect("on_configstring");
    module
        .on_snapshot(Arc::new(Snapshot::default()))
        .expect("on_snapshot");
    assert_eq!(module.push_usercmd(UserCmd::default()), 1);
    assert_eq!(module.push_usercmd(UserCmd::default()), 2);

    let _ = module
        .frame(&mut engine, CGameFrameInput::default())
        .expect("frame");
    assert_eq!(engine.submitted_outputs.len(), 1);

    // Trigger an intentional abort() inside the worker subprocess and assert the host survives!
    let err = module
        .on_server_command("__etgold_bridge_crash")
        .expect_err("worker crash must return CGameError cleanly");
    assert!(
        err.to_string().contains("worker") || err.to_string().contains("disconnected"),
        "unexpected error: {err}"
    );

    module.shutdown();
    let _ = std::fs::remove_dir_all(&work_dir);
}

#[test]
fn process_transport_enforces_fail_closed_trust_policy_before_spawn() {
    let dir = std::env::temp_dir().join(format!("etgold_bridge32_trust_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fake_mod = dir.join("fake_cgame.so");
    std::fs::write(&fake_mod, b"not-even-loaded-under-deny").unwrap();
    let hash = sha256_file_hex(&fake_mod).unwrap();
    assert_eq!(hash.len(), 64);

    // Deny policy refuses before spawning.
    let err = ProcessBridgeTransport::spawn(&ProcessBridgeConfig {
        worker_binary: worker_bin(),
        mod_name: "etpro".to_owned(),
        module_path: Some(fake_mod.clone()),
        work_dir: None,
        enable_sandbox: true,
        trust_policy: NativeBridgeTrustPolicy::Deny,
        user_approved: true,
    })
    .err()
    .expect("Deny policy must reject");
    assert!(err.to_string().contains("denied"));

    // PromptUser without approval refuses.
    let err = ProcessBridgeTransport::spawn(&ProcessBridgeConfig {
        worker_binary: worker_bin(),
        mod_name: "etpro".to_owned(),
        module_path: Some(fake_mod.clone()),
        work_dir: None,
        enable_sandbox: true,
        trust_policy: NativeBridgeTrustPolicy::PromptUser,
        user_approved: false,
    })
    .err()
    .expect("unapproved PromptUser must reject");
    assert!(err.to_string().contains("consent"));

    // AllowPinnedHashes with wrong hash refuses.
    let mut wrong = BTreeSet::new();
    wrong.insert("0".repeat(64));
    let err = ProcessBridgeTransport::spawn(&ProcessBridgeConfig {
        worker_binary: worker_bin(),
        mod_name: "etpro".to_owned(),
        module_path: Some(fake_mod.clone()),
        work_dir: None,
        enable_sandbox: true,
        trust_policy: NativeBridgeTrustPolicy::AllowPinnedHashes {
            allowed_sha256: wrong,
        },
        user_approved: true,
    })
    .err()
    .expect("unpinned hash must reject");
    assert!(err.to_string().contains("denied"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn real_worker_loads_synthetic_c_shared_library_and_contains_native_abort() {
    use std::process::Command;

    let cc_ok = Command::new("cc").arg("--version").output().is_ok();
    if !cc_ok {
        return;
    }

    let dir = std::env::temp_dir().join(format!("etgold_bridge32_c_so_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("synthetic_cgame.c");
    let so = dir.join("synthetic_cgame.so");
    std::fs::write(
        &src,
        r#"
#include <stdint.h>
#include <stdlib.h>

typedef intptr_t (*syscall_t)(intptr_t, ...);
static syscall_t g_syscall = 0;

void dllEntry(syscall_t syscallptr) {
    g_syscall = syscallptr;
}

intptr_t vmMain(int command, int arg0, int arg1, int arg2, int arg3,
                int arg4, int arg5, int arg6, int arg7,
                int arg8, int arg9, int arg10, int arg11) {
    (void)arg1; (void)arg2; (void)arg3; (void)arg4; (void)arg5;
    (void)arg6; (void)arg7; (void)arg8; (void)arg9; (void)arg10; (void)arg11;
    if (command == 0) {
        if (g_syscall) { (void)g_syscall(0); }
        return 0; // CG_INIT ok
    }
    if (command == 2 && arg0 == 9999) {
        abort(); // simulate native mod crash
    }
    return 0;
}
"#,
    )
    .unwrap();

    let status = Command::new("cc")
        .args(["-shared", "-fPIC", "-O1", "-o"])
        .arg(&so)
        .arg(&src)
        .status()
        .expect("invoke cc");
    assert!(
        status.success(),
        "failed to compile synthetic C test module"
    );

    let hash = sha256_file_hex(&so).unwrap();
    let mut pinned = BTreeSet::new();
    pinned.insert(hash.clone());

    let transport = ProcessBridgeTransport::spawn(&ProcessBridgeConfig {
        worker_binary: worker_bin(),
        mod_name: "etpro".to_owned(),
        module_path: Some(so.clone()),
        work_dir: Some(dir.clone()),
        enable_sandbox: true,
        trust_policy: NativeBridgeTrustPolicy::AllowPinnedHashes {
            allowed_sha256: pinned,
        },
        user_approved: false,
    })
    .expect("spawn worker with pinned synthetic C module");
    assert_eq!(transport.module_sha256(), Some(hash.as_str()));

    let mut module = BridgeCGameModule::new("etpro", transport);
    let mut engine = RecordingEngineApi::default();
    module
        .init(&mut engine)
        .expect("init real C shared library inside sandboxed worker");
    let _ = module
        .frame(&mut engine, CGameFrameInput::default())
        .expect("frame via real C shared library");
    let _ = module
        .on_server_command("cp \"normal\"")
        .expect("normal server command");

    // Native abort() inside the C shared library crashes only the child worker, not the host!
    let crash_err = module
        .on_server_command("__etgold_bridge_crash")
        .expect_err("native C abort() must be contained by subprocess boundary");
    assert!(
        crash_err.to_string().contains("worker") || crash_err.to_string().contains("disconnected"),
        "unexpected error: {crash_err}"
    );

    module.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
