//! End-to-end integration tests spawning the real `etgold-bridge32` worker binary (#241, #247).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use etgold_bridge32::{
    DEFAULT_RESPONSE_TIMEOUT, ProcessBridgeConfig, ProcessBridgeTransport, os_hardening_supported,
    sha256_file_hex,
};
use etgold_cgame::{
    BinaryArch, BridgeCGameModule, CGameFrameInput, CGameModule, ClientEngineApi,
    NativeBridgeTrustPolicy, RecordingEngineApi,
};
use etgold_net::{Gamestate, Snapshot, UserCmd};

fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_etgold-bridge32"))
}

fn config(module_path: Option<PathBuf>, work_dir: Option<PathBuf>) -> ProcessBridgeConfig {
    ProcessBridgeConfig {
        worker_binary: worker_bin(),
        mod_name: "etpro".to_owned(),
        module_path,
        work_dir,
        // Hardening is Linux-only; elsewhere requesting it makes the worker refuse to start.
        enable_sandbox: os_hardening_supported(),
        trust_policy: NativeBridgeTrustPolicy::Deny,
        user_approved: false,
        response_timeout: DEFAULT_RESPONSE_TIMEOUT,
    }
}

fn frame_at(cg_time_ms: i32) -> CGameFrameInput {
    CGameFrameInput {
        cg_time_ms,
        ..CGameFrameInput::default()
    }
}

#[test]
fn real_worker_subprocess_executes_full_cgame_lifecycle() {
    let work_dir =
        std::env::temp_dir().join(format!("etgold_bridge32_lifecycle_{}", std::process::id()));
    std::fs::create_dir_all(&work_dir).unwrap();

    let transport =
        ProcessBridgeTransport::spawn(&config(None, Some(work_dir.clone()))).expect("spawn worker");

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

    // Server text has no special meaning to the worker: the old crash test hook is gone.
    module
        .on_server_command("__etgold_bridge_crash")
        .expect("server commands cannot crash the worker");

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
    let mut cfg = config(Some(fake_mod.clone()), None);
    cfg.user_approved = true;
    let err = ProcessBridgeTransport::spawn(&cfg)
        .err()
        .expect("Deny policy must reject");
    assert!(err.to_string().contains("denied"));

    // PromptUser without approval refuses.
    cfg.trust_policy = NativeBridgeTrustPolicy::PromptUser;
    cfg.user_approved = false;
    let err = ProcessBridgeTransport::spawn(&cfg)
        .err()
        .expect("unapproved PromptUser must reject");
    assert!(err.to_string().contains("consent"));

    // AllowPinnedHashes with wrong hash refuses.
    let mut wrong = BTreeSet::new();
    wrong.insert("0".repeat(64));
    cfg.trust_policy = NativeBridgeTrustPolicy::AllowPinnedHashes {
        allowed_sha256: wrong,
    };
    cfg.user_approved = true;
    let err = ProcessBridgeTransport::spawn(&cfg)
        .err()
        .expect("unpinned hash must reject");
    assert!(err.to_string().contains("denied"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// Synthetic `cgame` used to exercise the worker: `CG_DRAW_ACTIVE_FRAME` aborts at
/// `serverTime == 9999` and spins forever at `7777`; `CG_CONSOLE_COMMAND` makes a syscall.
#[cfg(unix)]
const SYNTHETIC_CGAME_C: &str = r#"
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
    if (command == 2) {               /* CG_CONSOLE_COMMAND */
        if (g_syscall) { (void)g_syscall(0); }
        return 0;
    }
    if (command == 3 && arg0 == 9999) { /* CG_DRAW_ACTIVE_FRAME */
        abort();
    }
    if (command == 3 && arg0 == 7777) {
        for (;;) { }
    }
    return 0;
}
"#;

/// Compiles [`SYNTHETIC_CGAME_C`] into `dir`, or `None` when no C compiler is available.
#[cfg(unix)]
fn build_synthetic_cgame(dir: &Path) -> Option<PathBuf> {
    use std::process::Command;

    Command::new("cc").arg("--version").output().ok()?;
    std::fs::create_dir_all(dir).unwrap();
    let src = dir.join("synthetic_cgame.c");
    let so = dir.join("synthetic_cgame.so");
    std::fs::write(&src, SYNTHETIC_CGAME_C).unwrap();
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
    Some(so)
}

#[cfg(unix)]
fn spawn_pinned(
    so: &Path,
    dir: &Path,
    timeout: Duration,
) -> BridgeCGameModule<ProcessBridgeTransport> {
    let hash = sha256_file_hex(so).unwrap();
    let mut pinned = BTreeSet::new();
    pinned.insert(hash.clone());
    let mut cfg = config(Some(so.to_path_buf()), Some(dir.to_path_buf()));
    cfg.trust_policy = NativeBridgeTrustPolicy::AllowPinnedHashes {
        allowed_sha256: pinned,
    };
    cfg.response_timeout = timeout;
    let transport =
        ProcessBridgeTransport::spawn(&cfg).expect("spawn worker with pinned synthetic C module");
    assert_eq!(transport.module_sha256(), Some(hash.as_str()));
    BridgeCGameModule::new("etpro", transport)
}

#[cfg(unix)]
#[test]
fn real_worker_loads_synthetic_c_shared_library_and_contains_native_abort() {
    let dir = std::env::temp_dir().join(format!("etgold_bridge32_c_so_{}", std::process::id()));
    let Some(so) = build_synthetic_cgame(&dir) else {
        return;
    };

    let mut module = spawn_pinned(&so, &dir, DEFAULT_RESPONSE_TIMEOUT);
    let mut engine = RecordingEngineApi::default();
    module
        .init(&mut engine)
        .expect("init real C shared library inside the worker");
    let _ = module
        .frame(&mut engine, frame_at(100))
        .expect("frame via real C shared library");

    // Native abort() inside the C shared library crashes only the child worker, not the host.
    let crash_err = module
        .frame(&mut engine, frame_at(9999))
        .expect_err("native C abort() must be contained by the subprocess boundary");
    assert!(
        crash_err.to_string().contains("worker"),
        "unexpected error: {crash_err}"
    );
    // Later calls fail fast instead of touching the dead worker.
    assert!(module.frame(&mut engine, frame_at(100)).is_err());

    module.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn hung_native_module_times_out_instead_of_freezing_the_host() {
    let dir = std::env::temp_dir().join(format!("etgold_bridge32_hang_{}", std::process::id()));
    let Some(so) = build_synthetic_cgame(&dir) else {
        return;
    };

    let mut module = spawn_pinned(&so, &dir, Duration::from_millis(500));
    let mut engine = RecordingEngineApi::default();
    module.init(&mut engine).expect("init");
    let started = std::time::Instant::now();
    let err = module
        .frame(&mut engine, frame_at(7777))
        .expect_err("a spinning module must time out");
    assert!(started.elapsed() < Duration::from_secs(5), "host blocked");
    assert!(
        err.to_string().contains("did not reply"),
        "unexpected: {err}"
    );

    module.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn engine_syscalls_stop_the_worker_with_a_clear_unimplemented_trap_error() {
    let dir = std::env::temp_dir().join(format!("etgold_bridge32_trap_{}", std::process::id()));
    let Some(so) = build_synthetic_cgame(&dir) else {
        return;
    };

    let mut module = spawn_pinned(&so, &dir, DEFAULT_RESPONSE_TIMEOUT);
    let mut engine = RecordingEngineApi::default();
    module.init(&mut engine).expect("init");
    let err = module
        .on_server_command("cp \"hello\"")
        .expect_err("a module syscall must stop the worker, not return fabricated data");
    assert!(
        err.to_string()
            .contains(etgold_bridge32::UNIMPLEMENTED_TRAP_MESSAGE),
        "unexpected error: {err}"
    );

    module.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
