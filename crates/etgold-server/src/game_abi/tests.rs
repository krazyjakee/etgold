use std::collections::HashMap;
use std::ffi::c_int;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel, BspNode,
    BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_cvar::CmdArgs;
use etgold_net::UserCmd;
use etgold_physics::{
    CONTENTS_BODY, CONTENTS_SOLID, CONTENTS_TRIGGER, CollisionWorld, IbspCollisionWorld,
    LinkedEntity, MASK_SOLID, TraceResult,
};
use glam::Vec3;

use super::ffi_types::{CPlayerState, CQTime, CSharedEntity};
use super::native_host::{
    ActiveCallGuard, NativeHostContext, etgold_vm_call_guarded, read_c_bytes, read_c_str,
    validated_strided_ptr,
};
use super::pc_lexer::tokenize_pc_source;
use super::*;
use crate::config::CLASSIC_MAX_CLIENTS;

struct MockEngine {
    world: IbspCollisionWorld,
    now_ms: i32,
    printed: Vec<String>,
    fatal: Option<String>,
    server_cmds_raw: Vec<(i32, Vec<u8>)>,
    cvars: HashMap<String, String>,
    latched_cvars: HashMap<String, String>,
    portal_adjustments: Vec<(i32, i32, bool)>,
    vfs_files: HashMap<String, Vec<u8>>,
    open_files: HashMap<i32, (Vec<u8>, usize)>,
    next_fh: i32,
    linked: Vec<LinkedEntity>,
    unlinked: Vec<i32>,
    cvar_descriptions: HashMap<String, String>,
    sounds: Vec<(String, bool, i32)>,
    bot_alloc_result: i32,
    bot_alloc_requests: Vec<i32>,
    bot_freed: Vec<i32>,
    bot_usercmds: HashMap<i32, UserCmd>,
    active_bots: Vec<i32>,
    dropped_clients: Vec<(i32, String)>,
    userinfos: HashMap<i32, String>,
    cmd_args: CmdArgs,
}

impl MockEngine {
    fn new(world: IbspCollisionWorld) -> Self {
        Self {
            world,
            now_ms: 1234,
            printed: Vec::new(),
            fatal: None,
            server_cmds_raw: Vec::new(),
            cvars: HashMap::new(),
            latched_cvars: HashMap::new(),
            portal_adjustments: Vec::new(),
            vfs_files: HashMap::new(),
            open_files: HashMap::new(),
            next_fh: 1,
            linked: Vec::new(),
            unlinked: Vec::new(),
            cvar_descriptions: HashMap::new(),
            sounds: Vec::new(),
            bot_alloc_result: -1,
            bot_alloc_requests: Vec::new(),
            bot_freed: Vec::new(),
            bot_usercmds: HashMap::new(),
            active_bots: Vec::new(),
            dropped_clients: Vec::new(),
            userinfos: HashMap::new(),
            cmd_args: CmdArgs::tokenize(""),
        }
    }
}

impl GameEngineBridge for MockEngine {
    fn print(&mut self, text: &str) {
        self.printed.push(text.to_owned());
    }
    fn error(&mut self, text: &str) {
        self.fatal = Some(text.to_owned());
    }
    fn milliseconds(&self) -> i32 {
        self.now_ms
    }
    fn cvar_set(&mut self, name: &str, value: &str) {
        self.cvars.insert(name.to_owned(), value.to_owned());
    }
    fn cvar_integer(&self, name: &str) -> i32 {
        self.cvars
            .get(name)
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
    }
    fn cvar_string(&self, name: &str) -> String {
        self.cvars.get(name).cloned().unwrap_or_default()
    }
    fn cvar_latched_string(&self, name: &str) -> String {
        self.latched_cvars
            .get(name)
            .cloned()
            .unwrap_or_else(|| self.cvar_string(name))
    }
    fn argc(&self) -> usize {
        self.cmd_args.argc()
    }
    fn argv(&self, index: usize) -> String {
        self.cmd_args.argv(index).to_owned()
    }
    fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
    fn drop_client(&mut self, client_num: i32, reason: &str) {
        self.dropped_clients.push((client_num, reason.to_owned()));
    }
    fn send_server_command(&mut self, _client_num: i32, _text: &str) {}
    fn send_server_command_bytes(&mut self, client_num: i32, raw: &[u8]) {
        self.server_cmds_raw.push((client_num, raw.to_vec()));
    }
    fn set_configstring(&mut self, _index: u16, _value: &str) {}
    fn get_configstring(&self, _index: u16) -> String {
        String::new()
    }
    fn get_userinfo(&self, client_num: i32) -> String {
        self.userinfos.get(&client_num).cloned().unwrap_or_default()
    }
    fn set_userinfo(&mut self, client_num: i32, value: &str) {
        self.userinfos.insert(client_num, value.to_owned());
    }
    fn get_serverinfo(&self) -> String {
        String::new()
    }
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        _mins: Vec3,
        _maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        let mut tr = TraceResult::clear(end);
        tr.entity_num = pass_entity_num;
        tr.contents = content_mask;
        tr.fraction = if capsule { 0.25 } else { 0.5 };
        tr.end_pos = start.lerp(end, tr.fraction);
        tr
    }
    fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        self.world
            .point_contents_world_and_entities(point, pass_entity_num)
    }
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.in_pvs(p1, p2)
    }
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.in_pvs_ignore_portals(p1, p2)
    }
    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        self.portal_adjustments.push((area1, area2, open));
        self.world.adjust_area_portal_state(area1, area2, open);
    }
    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.world.areas_connected(area1, area2)
    }
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        self.world.entities_in_box(mins, maxs, max_count)
    }
    fn get_usercmd(&self, client_num: i32) -> UserCmd {
        self.bot_usercmds
            .get(&client_num)
            .copied()
            .unwrap_or_default()
    }
    fn bot_allocate_client(&mut self, client_num: i32) -> i32 {
        self.bot_alloc_requests.push(client_num);
        self.bot_alloc_result
    }
    fn bot_free_client(&mut self, client_num: i32) {
        self.bot_freed.push(client_num);
    }
    fn bot_user_command(&mut self, client_num: i32, cmd: UserCmd) -> bool {
        self.bot_usercmds.insert(client_num, cmd);
        self.active_bots.contains(&client_num)
    }
    fn bot_command_target_ready(&self, client_num: i32) -> bool {
        self.active_bots.contains(&client_num)
    }
    fn replace_cmd_args(&mut self, args: CmdArgs) -> CmdArgs {
        std::mem::replace(&mut self.cmd_args, args)
    }
    fn next_entity_token(&mut self) -> Option<String> {
        None
    }
    fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
        Vec::new()
    }
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
        let data = self.vfs_files.get(path)?.clone();
        let len = data.len() as i32;
        let fh = self.next_fh;
        self.next_fh += 1;
        self.open_files.insert(fh, (data, 0));
        Some((fh, len))
    }
    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
        let Some((data, cursor)) = self.open_files.get_mut(&handle) else {
            return Vec::new();
        };
        let take = data.len().saturating_sub(*cursor).min(len);
        let out = data[*cursor..*cursor + take].to_vec();
        *cursor += take;
        out
    }
    fn fs_close(&mut self, handle: i32) {
        self.open_files.remove(&handle);
    }
    fn set_brush_model(&mut self, _entity_num: i32, model_name: &str) -> Option<(i32, Vec3, Vec3)> {
        let idx = model_name.strip_prefix('*')?.parse::<usize>().ok()?;
        let (mins, maxs) = self.world.inline_model_bounds(idx)?;
        Some((idx as i32, mins, maxs))
    }
    fn link_entity(&mut self, entity: LinkedEntity) {
        self.linked.push(entity);
        self.world.link_entity(entity);
    }
    fn unlink_entity(&mut self, entity_num: i32) {
        self.unlinked.push(entity_num);
        self.world.unlink_entity(entity_num);
    }
    fn register_sound(&mut self, sample: &str, compressed: bool) -> i32 {
        let duration_ms = (sample.len() as i32) * 100;
        self.sounds
            .push((sample.to_owned(), compressed, duration_ms));
        self.sounds.len() as i32
    }
    fn get_sound_length(&self, sfx_handle: i32) -> i32 {
        usize::try_from(sfx_handle)
            .ok()
            .and_then(|h| h.checked_sub(1))
            .and_then(|idx| self.sounds.get(idx))
            .map_or(0, |&(_, _, ms)| ms)
    }
    fn cvar_set_description(&mut self, name: &str, description: &str) {
        self.cvar_descriptions
            .insert(name.to_owned(), description.to_owned());
    }
    fn collision_world(&self) -> &dyn CollisionWorld {
        &self.world
    }
    fn fatal_error(&self) -> Option<&str> {
        self.fatal.as_deref()
    }
}

fn make_two_area_bmodel_world() -> IbspCollisionWorld {
    let shaders = vec![BspShader {
        name: "textures/test/solid".to_owned(),
        surface_flags: 0,
        content_flags: CONTENTS_SOLID as i32,
    }];
    let mut planes = vec![BspPlane {
        normal: Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    let mut brushes = Vec::new();

    let bmodel_mins = Vec3::new(-16.0, -16.0, -16.0);
    let bmodel_maxs = Vec3::new(16.0, 16.0, 16.0);
    let faces = [
        (Vec3::X, bmodel_maxs.x),
        (-Vec3::X, -bmodel_mins.x),
        (Vec3::Y, bmodel_maxs.y),
        (-Vec3::Y, -bmodel_mins.y),
        (Vec3::Z, bmodel_maxs.z),
        (-Vec3::Z, -bmodel_mins.z),
    ];
    let first_side = brush_sides.len() as i32;
    for (normal, dist) in faces {
        let plane_num = planes.len() as i32;
        planes.push(BspPlane { normal, dist });
        brush_sides.push(BspBrushSide {
            plane_num,
            shader_num: 0,
        });
    }
    brushes.push(BspBrush {
        first_side,
        num_sides: 6,
        shader_num: 0,
    });

    let nodes = vec![BspNode {
        plane: 0,
        children: [-2, -1], // x >= 0 -> leaf 1 (area 1), x < 0 -> leaf 0 (area 0)
        mins: [-256, -256, -256],
        maxs: [256, 256, 256],
    }];
    let leaves = vec![
        BspLeaf {
            cluster: 0,
            area: 0,
            mins: [-256, -256, -256],
            maxs: [0, 256, 256],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        },
        BspLeaf {
            cluster: 1,
            area: 1,
            mins: [0, -256, -256],
            maxs: [256, 256, 256],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        },
    ];
    let models = vec![
        BspModel {
            mins: Vec3::splat(-256.0),
            maxs: Vec3::splat(256.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 0,
        },
        BspModel {
            mins: bmodel_mins,
            maxs: bmodel_maxs,
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 1,
        },
    ];
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders,
        planes,
        nodes,
        leaves,
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models,
        brushes,
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    IbspCollisionWorld::from_bsp(&bsp, "")
}

fn zeroed_shared_entity() -> CSharedEntity {
    // SAFETY: `CSharedEntity` is a `#[repr(C)]` POD struct of integer/float primitives where
    // all-zero bytes are a valid state.
    unsafe { std::mem::zeroed() }
}

static AFTER_G_ERROR_EXECUTED: AtomicBool = AtomicBool::new(false);

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn fake_vm_main(
    cmd: c_int,
    a0: c_int,
    a1: c_int,
    _a2: c_int,
    _a3: c_int,
    _a4: c_int,
    _a5: c_int,
    _a6: c_int,
    a7: c_int,
    a8: c_int,
    _a9: c_int,
    _a10: c_int,
    a11: c_int,
) -> isize {
    if cmd == 0 {
        return (a0 + a1 + a7 + a8 + a11) as isize;
    }
    let msg = b"fatal qagame boom\0";
    // SAFETY: Called under `ActiveCallGuard` + `etgold_vm_call_guarded` with a valid C string.
    unsafe {
        etgold_qagame_syscall(game_import::G_ERROR, msg.as_ptr());
    }
    AFTER_G_ERROR_EXECUTED.store(true, Ordering::SeqCst);
    99
}

#[test]
fn variadic_trampoline_dispatches_multi_arg_syscalls() {
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    engine.now_ms = 4321;
    engine.cvars.insert("g_gametype".to_owned(), "2".to_owned());
    engine
        .latched_cvars
        .insert("g_gametype".to_owned(), "4".to_owned());
    let mut host = NativeHostContext::default();
    let guard = ActiveCallGuard::install(&mut engine, &mut host);

    // 0-arg syscall: G_MILLISECONDS
    // SAFETY: `ActiveCallGuard` is installed and arg count matches `G_MILLISECONDS`.
    let ms = unsafe { etgold_qagame_syscall(game_import::G_MILLISECONDS) };
    assert_eq!(ms, 4321);

    // 1-arg syscall: G_PRINT with Latin-1 bytes (no U+FFFD corruption)
    let msg = b"W\xfcrzburg\0";
    // SAFETY: Valid NUL-terminated C string for `G_PRINT`.
    unsafe { etgold_qagame_syscall(game_import::G_PRINT, msg.as_ptr()) };

    // 2-arg syscall: G_SEND_SERVER_COMMAND preserves raw Latin-1 bytes
    let cmd = b"chat \"J\xf6rg\"\0";
    // SAFETY: Valid `int` clientNum and NUL-terminated C string for `G_SEND_SERVER_COMMAND`.
    unsafe {
        etgold_qagame_syscall(
            game_import::G_SEND_SERVER_COMMAND,
            -1 as c_int,
            cmd.as_ptr(),
        );
    }

    // 3-arg syscall: G_CVAR_LATCHED_VARIABLE_STRING_BUFFER returns latched value ("4")
    let cname = b"g_gametype\0";
    let mut buf = [0u8; 32];
    // SAFETY: Valid C string name and writable 32-byte buffer.
    unsafe {
        etgold_qagame_syscall(
            game_import::G_CVAR_LATCHED_VARIABLE_STRING_BUFFER,
            cname.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as c_int,
        );
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    assert_eq!(&buf[..end], b"4");

    // 7-arg syscall: G_TRACE (exercises register + stack variadic args)
    let mut tr = CTrace::default();
    let start = [0.0f32, 0.0, 0.0];
    let mins = [-16.0f32, -16.0, -24.0];
    let maxs = [16.0f32, 16.0, 48.0];
    let end_pt = [100.0f32, 0.0, 0.0];
    // SAFETY: All 5 pointers and 2 `c_int` args match `G_TRACE`.
    unsafe {
        etgold_qagame_syscall(
            game_import::G_TRACE,
            std::ptr::from_mut(&mut tr),
            start.as_ptr(),
            mins.as_ptr(),
            maxs.as_ptr(),
            end_pt.as_ptr(),
            42 as c_int,
            MASK_SOLID as c_int,
        );
    }
    assert_eq!(tr.entity_num, 42);
    assert_eq!(tr.contents, MASK_SOLID as i32);
    assert_eq!(tr.fraction, 0.5);

    drop(guard);
    assert_eq!(engine.printed, vec!["Würzburg"]);
    assert_eq!(
        engine.server_cmds_raw,
        vec![(-1, b"chat \"J\xf6rg\"".to_vec())]
    );
}

#[test]
fn guarded_vm_call_unwinds_on_g_error_without_returning_to_caller() {
    AFTER_G_ERROR_EXECUTED.store(false, Ordering::SeqCst);
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    let mut host = NativeHostContext::default();
    let guard = ActiveCallGuard::install(&mut engine, &mut host);

    let mut args = [0 as c_int; 12];
    args[0] = 10;
    args[1] = 20;
    args[7] = 3;
    args[8] = 4;
    args[11] = 5;
    let mut out: isize = 0;
    // SAFETY: `fake_vm_main` matches `VmMainFn` and `args` has 12 `c_int` entries.
    let ok = unsafe { etgold_vm_call_guarded(fake_vm_main, 0, args.as_ptr(), &mut out) };
    assert_eq!(ok, 1);
    assert_eq!(out, 42);

    // SAFETY: `fake_vm_main(1, ...)` triggers `G_ERROR`, which must longjmp out cleanly.
    let ok_err = unsafe { etgold_vm_call_guarded(fake_vm_main, 1, args.as_ptr(), &mut out) };
    assert_eq!(ok_err, 0);
    assert_eq!(out, 0);
    assert!(
        !AFTER_G_ERROR_EXECUTED.load(Ordering::SeqCst),
        "code after G_ERROR inside vmMain must never execute"
    );
    drop(guard);
    assert_eq!(engine.fatal_error(), Some("fatal qagame boom"));
}

#[test]
fn read_c_str_is_bounded_and_preserves_latin1() {
    let non_nul_buf: [u8; 5] = [b'A', b'B', 0xFC, b'C', b'D'];
    let ptr = non_nul_buf.as_ptr() as isize;
    // SAFETY: `non_nul_buf` has 5 readable bytes; capping to 3 stops before reading out of bounds.
    let raw = unsafe { read_c_bytes(ptr, 3) };
    assert_eq!(raw, b"AB\xfc");
    // SAFETY: Same 3-byte bounded read.
    let decoded = unsafe { read_c_str(ptr, 3) };
    assert_eq!(decoded, "ABü");
}

#[test]
fn host_context_is_scoped_per_instance_and_resets_cleanly() {
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    engine
        .vfs_files
        .insert("scripts/test.script".to_owned(), b"alpha 123".to_vec());

    let mut host_a = NativeHostContext::default();
    let mut host_b = NativeHostContext::default();
    let fake_ents = 0u64;
    let fake_clients = 0u64;

    let handle_a = {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host_a);
        let path = b"scripts/test.script\0";
        // SAFETY: Valid syscall arguments under `ActiveCallGuard` for `host_a`.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_LOCATE_GAME_DATA,
                std::ptr::from_ref(&fake_ents),
                32 as c_int,
                512 as c_int,
                std::ptr::from_ref(&fake_clients),
                2048 as c_int,
            );
            etgold_qagame_syscall(game_import::BOTLIB_PC_LOAD_SOURCE, path.as_ptr()) as c_int
        }
    };
    assert!(handle_a > 0);
    assert_eq!(host_a.located.num_gentities, 32);
    assert_eq!(host_b.located.num_gentities, 0);

    // `host_b` must NOT see `host_a`'s PC source handle.
    {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host_b);
        let mut tok = CPcToken::default();
        // SAFETY: Valid `CPcToken` pointer under `ActiveCallGuard` for `host_b`.
        let read_ok = unsafe {
            etgold_qagame_syscall(
                game_import::BOTLIB_PC_READ_TOKEN,
                handle_a,
                std::ptr::from_mut(&mut tok),
            )
        };
        assert_eq!(read_ok, 0);
    }

    // `reset()` clears located data, pc sources, and cached entity areas.
    host_a.entity_areas.insert(7, (0, 1));
    host_a.reset();
    assert_eq!(host_a.located.num_gentities, 0);
    assert!(host_a.entity_areas.is_empty());
    assert!(host_a.pc_sources.read_token(handle_a).is_none());
}

#[test]
fn brush_model_solid_gating_entity_contact_and_area_portals() {
    let mut engine = MockEngine::new(make_two_area_bmodel_world());
    let mut host = NativeHostContext::default();

    let mut door = zeroed_shared_entity();
    door.s.number = 40;
    let model_name = b"*1\0";

    let mut trigger = zeroed_shared_entity();
    trigger.s.number = 41;
    trigger.r.mins = [-10.0, -10.0, -10.0];
    trigger.r.maxs = [10.0, 10.0, 10.0];
    trigger.r.contents = CONTENTS_TRIGGER as i32;

    let mut body = zeroed_shared_entity();
    body.s.number = 42;
    body.r.mins = [-18.0, -18.0, -24.0];
    body.r.maxs = [18.0, 18.0, 48.0];
    body.r.contents = CONTENTS_BODY as i32;

    {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        // `G_SET_BRUSH_MODEL` sets `r.contents = -1`, links, and caches `(0, 1)` areas.
        // SAFETY: Valid `CSharedEntity` and `"*1"` C string.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_SET_BRUSH_MODEL,
                std::ptr::from_mut(&mut door),
                model_name.as_ptr(),
            );
        }
        assert_eq!(door.r.contents, -1);
        assert_eq!(door.r.bmodel, 1);
        assert_eq!(door.s.solid, 0x00ff_ffff);

        // Unlink the door (e.g. destructible wall), then open its area portal via cached areas.
        // SAFETY: Valid `CSharedEntity` pointer.
        unsafe {
            etgold_qagame_syscall(game_import::G_UNLINKENTITY, std::ptr::from_mut(&mut door));
            etgold_qagame_syscall(
                game_import::G_ADJUST_AREA_PORTAL_STATE,
                std::ptr::from_mut(&mut door),
                1 as c_int,
            );
        }

        // Non-bmodel trigger must NOT encode `s.solid`; `CONTENTS_BODY` MUST encode `s.solid`.
        // SAFETY: Valid `CSharedEntity` pointers.
        unsafe {
            etgold_qagame_syscall(game_import::G_LINKENTITY, std::ptr::from_mut(&mut trigger));
            etgold_qagame_syscall(game_import::G_LINKENTITY, std::ptr::from_mut(&mut body));
        }
        assert_eq!(trigger.s.solid, 0);
        assert_ne!(body.s.solid, 0);

        // `G_ENTITY_CONTACT` & `G_ENTITY_CONTACTCAPSULE` on inline bmodel `*1` ([-16..16]^3).
        let hit_mins = [-4.0f32, -4.0, -4.0];
        let hit_maxs = [4.0f32, 4.0, 4.0];
        let miss_mins = [50.0f32, 50.0, 50.0];
        let miss_maxs = [60.0f32, 60.0, 60.0];
        // SAFETY: Valid `vec3_t` and `CSharedEntity` pointers.
        let (bmodel_hit, bmodel_miss, bmodel_cap_hit, box_hit, box_cap_miss) = unsafe {
            (
                etgold_qagame_syscall(
                    game_import::G_ENTITY_CONTACT,
                    hit_mins.as_ptr(),
                    hit_maxs.as_ptr(),
                    std::ptr::from_ref(&door),
                ),
                etgold_qagame_syscall(
                    game_import::G_ENTITY_CONTACT,
                    miss_mins.as_ptr(),
                    miss_maxs.as_ptr(),
                    std::ptr::from_ref(&door),
                ),
                etgold_qagame_syscall(
                    game_import::G_ENTITY_CONTACTCAPSULE,
                    hit_mins.as_ptr(),
                    hit_maxs.as_ptr(),
                    std::ptr::from_ref(&door),
                ),
                etgold_qagame_syscall(
                    game_import::G_ENTITY_CONTACT,
                    hit_mins.as_ptr(),
                    hit_maxs.as_ptr(),
                    std::ptr::from_ref(&trigger),
                ),
                etgold_qagame_syscall(
                    game_import::G_ENTITY_CONTACTCAPSULE,
                    miss_mins.as_ptr(),
                    miss_maxs.as_ptr(),
                    std::ptr::from_ref(&trigger),
                ),
            )
        };
        assert_eq!(bmodel_hit, 1);
        assert_eq!(bmodel_miss, 0);
        assert_eq!(bmodel_cap_hit, 1);
        assert_eq!(box_hit, 1);
        assert_eq!(box_cap_miss, 0);
    }

    assert_eq!(host.entity_areas.get(&40), Some(&(0, 1)));
    assert_eq!(engine.linked.len(), 3);
    assert_eq!(engine.unlinked, vec![40]);
    assert_eq!(engine.portal_adjustments, vec![(0, 1, true)]);
    assert!(engine.areas_connected(0, 1));
}

#[test]
fn trigger_bmodel_override_contents_hits_trigger_trace_and_skips_solid_trace() {
    let mut engine = MockEngine::new(make_two_area_bmodel_world());
    let mut host = NativeHostContext::default();
    let mut ents = [zeroed_shared_entity(); 44];
    ents[43].s.number = 43;
    ents[43].r.owner_num = etgold_net::ENTITYNUM_NONE;

    {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);
        // SAFETY: `ents` lives across the `G_LOCATE_GAME_DATA`, `G_SET_BRUSH_MODEL`,
        // `G_LINKENTITY`, and `G_TRACE` calls below.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_LOCATE_GAME_DATA,
                ents.as_mut_ptr(),
                ents.len() as c_int,
                std::mem::size_of::<CSharedEntity>() as c_int,
                std::ptr::null_mut::<u8>(),
                0 as c_int,
            );
            etgold_qagame_syscall(
                game_import::G_SET_BRUSH_MODEL,
                std::ptr::from_mut(&mut ents[43]),
                c"*1".as_ptr(),
            );
            // Match `SP_trigger_objective_info`: override `r.contents = CONTENTS_TRIGGER` on
            // an inline bmodel whose BSP brush shader only has `CONTENTS_SOLID`.
            ents[43].r.contents = CONTENTS_TRIGGER as i32;
            etgold_qagame_syscall(game_import::G_LINKENTITY, std::ptr::from_mut(&mut ents[43]));

            let start = [-40.0f32, 0.0, 0.0];
            let end = [0.0f32, 0.0, 0.0];
            let mut tr_trigger = CTrace::default();
            etgold_qagame_syscall(
                game_import::G_TRACE,
                std::ptr::from_mut(&mut tr_trigger),
                start.as_ptr(),
                std::ptr::null::<f32>(),
                std::ptr::null::<f32>(),
                end.as_ptr(),
                0 as c_int,
                CONTENTS_TRIGGER as c_int,
            );
            assert_eq!(tr_trigger.entity_num, 43);
            assert!(tr_trigger.fraction < 1.0);
            assert_eq!(tr_trigger.contents as u32, CONTENTS_TRIGGER);

            let mut tr_solid = CTrace::default();
            etgold_qagame_syscall(
                game_import::G_TRACE,
                std::ptr::from_mut(&mut tr_solid),
                start.as_ptr(),
                std::ptr::null::<f32>(),
                std::ptr::null::<f32>(),
                end.as_ptr(),
                0 as c_int,
                MASK_SOLID as c_int,
            );
            assert_ne!(tr_solid.entity_num, 43);

            let inside = [0.0f32, 0.0, 0.0];
            let pc =
                etgold_qagame_syscall(game_import::G_POINT_CONTENTS, inside.as_ptr(), 0 as c_int)
                    as u32;
            assert_ne!(pc & CONTENTS_TRIGGER, 0);
        }
    }
}

#[test]
fn bot_alloc_and_free_forward_to_engine_bridge() {
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    let mut host = NativeHostContext::default();
    {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        // SAFETY: Valid `c_int` argument matching `G_BOT_ALLOCATE_CLIENT` / `G_BOT_FREE_CLIENT`.
        let (alloc_ret, free_ret) = unsafe {
            (
                etgold_qagame_syscall(game_import::G_BOT_ALLOCATE_CLIENT, -1 as c_int),
                etgold_qagame_syscall(game_import::G_BOT_FREE_CLIENT, 3 as c_int),
            )
        };
        assert_eq!(alloc_ret, -1);
        assert_eq!(free_ret, 0);
    }
    assert_eq!(engine.bot_alloc_requests, vec![-1]);
    assert_eq!(engine.bot_freed, vec![3]);

    engine.bot_alloc_result = 7;
    {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        // SAFETY: Valid `c_int` argument matching `G_BOT_ALLOCATE_CLIENT` / `G_BOT_FREE_CLIENT`.
        let (alloc_ret, free_ret) = unsafe {
            (
                etgold_qagame_syscall(game_import::G_BOT_ALLOCATE_CLIENT, 7 as c_int),
                etgold_qagame_syscall(game_import::G_BOT_FREE_CLIENT, 7 as c_int),
            )
        };
        assert_eq!(alloc_ret, 7);
        assert_eq!(free_ret, 0);
    }
    assert_eq!(engine.bot_alloc_requests, vec![-1, 7]);
    assert_eq!(engine.bot_freed, vec![3, 7]);
}

#[test]
fn real_time_calendar_breakdown_and_trap() {
    let epoch = CQTime::from_unix_secs(0);
    assert_eq!(
        epoch,
        CQTime {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 1,
            tm_mon: 0,
            tm_year: 70,
            tm_wday: 4,
            tm_yday: 0,
            tm_isdst: 0,
        }
    );

    // 2000-02-29 00:00:00 UTC (leap day, Tuesday)
    let leap_2000 = CQTime::from_unix_secs(951_782_400);
    assert_eq!(leap_2000.tm_year, 100);
    assert_eq!(leap_2000.tm_mon, 1);
    assert_eq!(leap_2000.tm_mday, 29);
    assert_eq!(leap_2000.tm_wday, 2);
    assert_eq!(leap_2000.tm_yday, 59);

    // 2024-03-01 00:00:00 UTC (day after leap day, Friday)
    let mar_2024 = CQTime::from_unix_secs(1_709_251_200);
    assert_eq!(mar_2024.tm_year, 124);
    assert_eq!(mar_2024.tm_mon, 2);
    assert_eq!(mar_2024.tm_mday, 1);
    assert_eq!(mar_2024.tm_wday, 5);
    assert_eq!(mar_2024.tm_yday, 60);

    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    let mut host = NativeHostContext::default();
    let _guard = ActiveCallGuard::install(&mut engine, &mut host);

    let mut qtime = CQTime::default();
    // SAFETY: Valid writable `CQTime` pointer and null pointer probe.
    let (secs, secs_null) = unsafe {
        (
            etgold_qagame_syscall(game_import::G_REAL_TIME, std::ptr::from_mut(&mut qtime)),
            etgold_qagame_syscall(game_import::G_REAL_TIME, std::ptr::null_mut::<CQTime>()),
        )
    };
    assert!(secs > 1_700_000_000);
    assert!(secs_null >= secs);
    assert!(qtime.tm_year >= 123);
    assert!((0..=11).contains(&qtime.tm_mon));
    assert!((1..=31).contains(&qtime.tm_mday));
}

#[test]
fn builtin_classic_host_uses_level_time_not_milliseconds() {
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    engine.now_ms = 500_000;

    let mut host = BuiltinClassicGameHost::new(Vec3::new(0.0, 0.0, 32.0));
    host.init(100, 1, false, &mut engine).expect("init");
    host.run_frame(250, &mut engine).expect("run_frame");
    host.client_begin(0, &mut engine).expect("client_begin");

    let ps = host.client_player_state(0);
    assert_eq!(ps.command_time, 250);
}

#[test]
fn validated_strided_ptr_and_client_slot_clamp() {
    let stride = std::mem::size_of::<CPlayerState>();
    let mut buf: [CPlayerState; 2] = [
        // SAFETY: `CPlayerState` is a `#[repr(C)]` POD struct of integer/float primitives.
        unsafe { std::mem::zeroed() },
        // SAFETY: Same POD invariant.
        unsafe { std::mem::zeroed() },
    ];
    buf[0].client_num = 7;
    buf[1].client_num = 8;
    let base = buf.as_ptr() as usize;

    assert!(validated_strided_ptr::<CPlayerState>(0, stride, 0).is_none());
    assert!(validated_strided_ptr::<CPlayerState>(base, stride - 1, 0).is_none());
    assert!(validated_strided_ptr::<CPlayerState>(base, stride, usize::MAX).is_none());
    assert!(validated_strided_ptr::<CPlayerState>(usize::MAX - 4, stride, 1).is_none());
    assert!(validated_strided_ptr::<CPlayerState>(base + 1, stride, 0).is_none());
    assert!(validated_strided_ptr::<CPlayerState>(base, stride, 1).is_some());

    // `NativeGameHost::client_player_state` clamps at `CLASSIC_MAX_CLIENTS` (64).
    let mut host = NativeGameHost {
        path: PathBuf::new(),
        loaded: None,
        host_ctx: NativeHostContext {
            located: LocatedGameData {
                gentities: 0,
                num_gentities: 0,
                gentity_size: 0,
                clients: base,
                client_size: stride,
            },
            ..NativeHostContext::default()
        },
        fatal_error: None,
    };
    assert_eq!(host.client_player_state(0).client_num, 7);
    assert_eq!(host.client_player_state(1).client_num, 8);
    let oob = host.client_player_state(CLASSIC_MAX_CLIENTS as i32);
    assert_eq!(oob.client_num, CLASSIC_MAX_CLIENTS as i32);
    assert_eq!(oob.origin, Vec3::ZERO);

    // `set_client_ping` writes `CPlayerState::ping` safely within `CLASSIC_MAX_CLIENTS`.
    host.set_client_ping(1, 42);
    host.set_client_ping(CLASSIC_MAX_CLIENTS as i32, 999);
    assert_eq!(buf[0].ping, 0);
    assert_eq!(buf[1].ping, 42);
}

#[test]
fn et_legacy_version_encoding_and_vm_ext_discovery_traps() {
    assert_eq!(etl_version(2, 83, 2, 0), 0x0253_0200);
    assert_eq!(ET_LEGACY_SERVER_VERSION_INT, 0x0253_0200);

    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    engine.cvars.insert("g_warmup".to_owned(), "20".to_owned());
    let mut host = NativeHostContext::default();

    {
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        let query_ext = |key: &[u8]| -> Option<String> {
            let mut buf = [0u8; 128];
            // SAFETY: Valid writable buffer and NUL-terminated key string under
            // `ActiveCallGuard`.
            let found = unsafe {
                etgold_qagame_syscall(
                    game_import::TRAP_GETVALUE,
                    buf.as_mut_ptr(),
                    buf.len() as c_int,
                    key.as_ptr(),
                )
            };
            if found == 0 {
                return None;
            }
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            Some(String::from_utf8_lossy(&buf[..end]).into_owned())
        };

        assert_eq!(
            query_ext(b"trap_DemoSupport_Game\0").as_deref(),
            Some("701")
        );
        assert_eq!(
            query_ext(b"trap_SnapshotCallbackExt_Game\0").as_deref(),
            Some("702")
        );
        assert_eq!(
            query_ext(b"trap_SnapshotSetClientMask_Game\0").as_deref(),
            Some("703")
        );
        assert_eq!(
            query_ext(b"trap_Cvar_SetDescription_Game\0").as_deref(),
            Some("704")
        );
        let ver = query_ext(b"engine_version\0").expect("engine_version");
        assert!(ver.starts_with("ET Legacy v2.83.2 ETGold/"));

        let demo_cmd = b"status\0";
        let cvar_name = b"g_warmup\0";
        let cvar_desc = b"Warmup duration in seconds\0";
        // SAFETY: Valid variadic syscall arguments matching traps 701..704.
        let (demo_ret, cb_ret) = unsafe {
            let r1 = etgold_qagame_syscall(game_import::G_DEMOSUPPORT, demo_cmd.as_ptr());
            let r2 = etgold_qagame_syscall(game_import::G_SNAPSHOT_CALLBACK_EXT, 1 as c_int);
            etgold_qagame_syscall(
                game_import::G_SNAPSHOT_SETCLIENTMASK,
                12 as c_int,
                0x0000_0005_0000_000Au64 as isize,
            );
            etgold_qagame_syscall(
                game_import::G_CVAR_SETDESCRIPTION,
                cvar_name.as_ptr(),
                cvar_desc.as_ptr(),
            );
            (r1, r2)
        };
        assert_eq!(demo_ret, 0);
        assert_eq!(cb_ret, 1);
    }

    let expected_mask = (0x0000_0005_0000_000Au64 as isize) as u64;
    assert!(host.snapshot_callback_ext);
    assert_eq!(
        host.entity_client_masks.get(&12).copied(),
        Some(expected_mask)
    );
    // `G_CVAR_SETDESCRIPTION` must record description without clobbering the cvar value.
    assert_eq!(engine.cvar_string("g_warmup"), "20");
    assert_eq!(
        engine.cvar_descriptions.get("g_warmup").map(String::as_str),
        Some("Warmup duration in seconds")
    );
}

#[test]
fn secondary_math_string_and_sound_traps() {
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    let mut host = NativeHostContext::default();
    let _guard = ActiveCallGuard::install(&mut engine, &mut host);

    // `G_REGISTERSOUND` (49) & `G_GET_SOUND_LENGTH` (50)
    let sample = b"sound/weapons/mp40.wav\0";
    // SAFETY: Valid C string and `c_int` arguments for traps 49/50.
    let sfx =
        unsafe { etgold_qagame_syscall(game_import::G_REGISTERSOUND, sample.as_ptr(), 1 as c_int) };
    assert_eq!(sfx, 1);
    // SAFETY: Valid handle argument for trap 50.
    let duration = unsafe { etgold_qagame_syscall(game_import::G_GET_SOUND_LENGTH, sfx as c_int) };
    assert_eq!(duration, 2200);

    // `G_STRNCPY` (102) copies and NUL-pads remainder
    let src = b"abc\0";
    let mut dst = [b'X'; 8];
    // SAFETY: Valid readable `src`, writable `dst`, and `size_t` count.
    let ret_ptr = unsafe {
        etgold_qagame_syscall(
            game_import::G_STRNCPY,
            dst.as_mut_ptr(),
            src.as_ptr(),
            dst.len(),
        )
    };
    assert_eq!(ret_ptr, dst.as_mut_ptr() as isize);
    assert_eq!(&dst, b"abc\0\0\0\0\0");

    // Float-as-int math traps: `G_SIN`, `G_COS`, `G_ATAN2`, `G_SQRT`, `G_FLOOR`, `G_CEIL`
    let f_bits = |v: f32| -> c_int { v.to_bits() as c_int };
    let from_ret = |r: isize| -> f32 { f32::from_bits(r as u32) };
    // SAFETY: Valid `c_int` float-bit arguments for traps 103..106, 110..111.
    unsafe {
        let sin_val = from_ret(etgold_qagame_syscall(
            game_import::G_SIN,
            f_bits(std::f32::consts::FRAC_PI_2),
        ));
        let cos_val = from_ret(etgold_qagame_syscall(game_import::G_COS, f_bits(0.0)));
        let atan_val = from_ret(etgold_qagame_syscall(
            game_import::G_ATAN2,
            f_bits(1.0),
            f_bits(1.0),
        ));
        let sqrt_val = from_ret(etgold_qagame_syscall(game_import::G_SQRT, f_bits(9.0)));
        let floor_val = from_ret(etgold_qagame_syscall(game_import::G_FLOOR, f_bits(2.7)));
        let ceil_val = from_ret(etgold_qagame_syscall(game_import::G_CEIL, f_bits(2.2)));
        assert!((sin_val - 1.0).abs() < 1e-5);
        assert!((cos_val - 1.0).abs() < 1e-5);
        assert!((atan_val - std::f32::consts::FRAC_PI_4).abs() < 1e-5);
        assert!((sqrt_val - 3.0).abs() < 1e-5);
        assert_eq!(floor_val, 2.0);
        assert_eq!(ceil_val, 3.0);
    }

    // `G_MATRIXMULTIPLY` (107)
    let m1 = [[1.0f32, 2.0, 0.0], [0.0, 1.0, 3.0], [0.0, 0.0, 1.0]];
    let m2 = [[2.0f32, 0.0, 0.0], [0.0, 2.0, 0.0], [1.0, 0.0, 2.0]];
    let mut m_out = [[0.0f32; 3]; 3];
    // SAFETY: Valid `float[3][3]` pointers for `G_MATRIXMULTIPLY`.
    unsafe {
        etgold_qagame_syscall(
            game_import::G_MATRIXMULTIPLY,
            std::ptr::from_ref(&m1),
            std::ptr::from_ref(&m2),
            std::ptr::from_mut(&mut m_out),
        );
    }
    assert_eq!(m_out[0], [2.0, 4.0, 0.0]);
    assert_eq!(m_out[1], [3.0, 2.0, 6.0]);
    assert_eq!(m_out[2], [1.0, 0.0, 2.0]);

    // `G_ANGLEVECTORS` (108) with yaw=90 deg -> forward=(0,1,0), right=(1,0,0), up=(0,0,1)
    let angles = [0.0f32, 90.0, 0.0];
    let mut fwd = [0.0f32; 3];
    let mut right = [0.0f32; 3];
    let mut up = [0.0f32; 3];
    // SAFETY: Valid `vec3_t` pointers for `G_ANGLEVECTORS`.
    unsafe {
        etgold_qagame_syscall(
            game_import::G_ANGLEVECTORS,
            angles.as_ptr(),
            fwd.as_mut_ptr(),
            right.as_mut_ptr(),
            up.as_mut_ptr(),
        );
    }
    assert!((Vec3::from_array(fwd) - Vec3::Y).length() < 1e-5);
    assert!((Vec3::from_array(right) - Vec3::X).length() < 1e-5);
    assert!((Vec3::from_array(up) - Vec3::Z).length() < 1e-5);

    // `G_PERPENDICULARVECTOR` (109)
    let src_vec = [0.6f32, 0.8, 0.0];
    let mut perp = [0.0f32; 3];
    // SAFETY: Valid `vec3_t` pointers for `G_PERPENDICULARVECTOR`.
    unsafe {
        etgold_qagame_syscall(
            game_import::G_PERPENDICULARVECTOR,
            perp.as_mut_ptr(),
            src_vec.as_ptr(),
        );
    }
    let p = Vec3::from_array(perp);
    assert!((p.length() - 1.0).abs() < 1e-5);
    assert!(p.dot(Vec3::from_array(src_vec)).abs() < 1e-5);
}

#[test]
fn pc_tokenizer_supports_hex_octal_punctuation_and_preprocessor() {
    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    engine.vfs_files.insert(
        "weapons/defs.h".to_owned(),
        b"#define BASE_DAMAGE 0x1A\n#define OCT_MASK 077\n#define FEATURE_ON\n".to_vec(),
    );
    engine.vfs_files.insert(
        "weapons/self.h".to_owned(),
        b"#include \"weapons/self.h\"\nreached\n".to_vec(),
    );
    engine.vfs_files.insert(
        "weapons/mp40.weap".to_owned(),
        concat!(
            "#include \"weapons/defs.h\"\n",
            "#ifdef FEATURE_ON\n",
            "damage BASE_DAMAGE\n",
            "mask OCT_MASK\n",
            "#else\n",
            "damage 999\n",
            "#endif\n",
            "#undef FEATURE_ON\n",
            "#ifndef FEATURE_ON\n",
            "rate 1.5f\n",
            "#endif\n",
            "a == b != c <= d >= e && f || g += h -> i\n",
            "#include \"weapons/self.h\"\n",
        )
        .as_bytes()
        .to_vec(),
    );

    let mut host = NativeHostContext::default();
    let _guard = ActiveCallGuard::install(&mut engine, &mut host);

    let path = b"weapons/mp40.weap\0";
    // SAFETY: Valid C filename under `ActiveCallGuard`.
    let handle = unsafe {
        etgold_qagame_syscall(game_import::BOTLIB_PC_LOAD_SOURCE, path.as_ptr()) as c_int
    };
    assert!(handle > 0);

    let mut tokens = Vec::new();
    loop {
        let mut tok = CPcToken::default();
        // SAFETY: Valid writable `CPcToken` pointer under `ActiveCallGuard`.
        let ok = unsafe {
            etgold_qagame_syscall(
                game_import::BOTLIB_PC_READ_TOKEN,
                handle,
                std::ptr::from_mut(&mut tok),
            )
        };
        if ok == 0 {
            break;
        }
        let end = tok
            .string
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(tok.string.len());
        let text = String::from_utf8_lossy(&tok.string[..end]).into_owned();
        tokens.push((
            tok.token_type,
            tok.subtype,
            tok.intvalue,
            tok.floatvalue,
            text,
        ));
    }

    // `damage 0x1A`
    assert_eq!(tokens[0].4, "damage");
    assert_eq!(tokens[1].0, pc_token::TT_NUMBER);
    assert_eq!(tokens[1].1, pc_token::TT_HEX | pc_token::TT_INTEGER);
    assert_eq!(tokens[1].2, 26);
    assert_eq!(tokens[1].3, 26.0);

    // `mask 077`
    assert_eq!(tokens[2].4, "mask");
    assert_eq!(tokens[3].0, pc_token::TT_NUMBER);
    assert_eq!(tokens[3].1, pc_token::TT_OCTAL | pc_token::TT_INTEGER);
    assert_eq!(tokens[3].2, 63);
    assert_eq!(tokens[3].3, 63.0);

    // `rate 1.5f` (proves `#undef FEATURE_ON` + `#ifndef FEATURE_ON` + float suffix)
    assert_eq!(tokens[4].4, "rate");
    assert_eq!(tokens[5].0, pc_token::TT_NUMBER);
    assert_eq!(tokens[5].1, pc_token::TT_DECIMAL | pc_token::TT_FLOAT);
    assert!((tokens[5].3 - 1.5).abs() < 1e-6);

    // Multi-character punctuation with canonical id Tech 3 `P_*` subtypes
    let puncts: Vec<(&str, i32)> = tokens
        .iter()
        .filter(|t| t.0 == pc_token::TT_PUNCTUATION)
        .map(|t| (t.4.as_str(), t.1))
        .collect();
    assert_eq!(
        puncts,
        vec![
            ("==", pc_token::P_LOGIC_EQ),
            ("!=", pc_token::P_LOGIC_UNEQ),
            ("<=", pc_token::P_LOGIC_LEQ),
            (">=", pc_token::P_LOGIC_GEQ),
            ("&&", pc_token::P_LOGIC_AND),
            ("||", pc_token::P_LOGIC_OR),
            ("+=", pc_token::P_ADD_ASSIGN),
            ("->", pc_token::P_POINTERREF),
        ]
    );
    // Recursive self-include terminated cleanly within `PC_MAX_INCLUDE_DEPTH`.
    assert!(tokens.iter().any(|t| t.4 == "reached"));

    // Standalone `tokenize_pc_source` handles self-referential `#define` without looping.
    let direct = tokenize_pc_source("#define LOOP LOOP\nLOOP << 2");
    assert_eq!(direct.len(), 3);
    assert_eq!(direct[0].text, "LOOP");
    assert_eq!(direct[1].subtype, pc_token::P_LSHIFT);
    assert_eq!(direct[2].intvalue, 2);
}

#[test]
fn pc_preprocessor_bounds_include_fan_out_cycles_and_macro_bombs() {
    use super::pc_lexer::preprocess_and_tokenize_pc_source;

    let texts = |toks: &[super::pc_lexer::PcTokenEntry]| -> Vec<String> {
        toks.iter().map(|t| t.text.clone()).collect()
    };
    // Mutual include cycle: each file is expanded once, then the back-edge is skipped.
    let mut cyclic = |name: &str| match name {
        "a.h" => Some("#include \"b.h\"\nA\n".to_owned()),
        "b.h" => Some("#include \"a.h\"\nB\n".to_owned()),
        _ => None,
    };
    let toks = preprocess_and_tokenize_pc_source("top", "#include \"a.h\"\n", &mut cyclic);
    assert_eq!(texts(&toks), ["B", "A"]);

    // 32 × 16 token-free include fan-out stops at the total include budget (15 full `mid`s).
    let mut fan = |name: &str| match name {
        "mid.h" => Some("#include \"leaf.h\"\n".repeat(16)),
        "leaf.h" => Some("x\n".to_owned()),
        _ => None,
    };
    let top = "#include \"mid.h\"\n".repeat(32);
    let toks = preprocess_and_tokenize_pc_source("top", &top, &mut fan);
    assert_eq!(toks.len(), 15 * 16);

    // Empty-bodied macros nested 8-wide, 10 deep (~10⁹ steps) stop at the expansion budget.
    let mut bomb = String::from("#define L0\n");
    for level in 1..=10 {
        let body = format!("L{} ", level - 1).repeat(8);
        bomb.push_str(&format!("#define L{level} {body}\n"));
    }
    bomb.push_str("L10 end\n");
    assert!(tokenize_pc_source(&bomb).is_empty());
}

#[test]
fn snapshot_entities_with_meta_exposes_sv_flags_bounds_and_client_masks() {
    let mut ents = [
        zeroed_shared_entity(),
        zeroed_shared_entity(),
        zeroed_shared_entity(),
        zeroed_shared_entity(),
    ];
    // Entity 0: unlinked -> skipped
    ents[0].r.linked = 0;
    // Entity 1: SVF_NOCLIENT -> skipped
    ents[1].r.linked = 1;
    ents[1].r.sv_flags = SVF_NOCLIENT;
    // Entity 2: SVF_BROADCAST + snapshot_callback + bmodel bounds
    ents[2].r.linked = 1;
    ents[2].r.sv_flags = SVF_BROADCAST;
    ents[2].r.absmin = [-10.0, -20.0, -30.0];
    ents[2].r.absmax = [10.0, 20.0, 30.0];
    ents[2].r.snapshot_callback = 1;
    // Entity 3: SVF_CLIENTMASK with 64-bit mask overridden via `G_SNAPSHOT_SETCLIENTMASK`
    ents[3].r.linked = 1;
    ents[3].r.sv_flags = SVF_CLIENTMASK;
    ents[3].r.single_client = 0b0010;

    let mut host_ctx = NativeHostContext {
        located: LocatedGameData {
            gentities: ents.as_ptr() as usize,
            num_gentities: ents.len(),
            gentity_size: std::mem::size_of::<CSharedEntity>(),
            clients: 0,
            client_size: 0,
        },
        ..NativeHostContext::default()
    };
    host_ctx.entity_client_masks.insert(3, 1u64 << 40);

    let host = NativeGameHost {
        path: PathBuf::new(),
        loaded: None,
        host_ctx,
        fatal_error: None,
    };

    let meta = host.snapshot_entities_with_meta();
    assert_eq!(meta.len(), 2);

    assert_eq!(meta[0].entity.number, 2);
    assert_eq!(meta[0].sv_flags, SVF_BROADCAST);
    assert_eq!(meta[0].absmin, Vec3::new(-10.0, -20.0, -30.0));
    assert_eq!(meta[0].absmax, Vec3::new(10.0, 20.0, 30.0));
    assert!(meta[0].snapshot_callback);

    assert_eq!(meta[1].entity.number, 3);
    assert_eq!(meta[1].sv_flags, SVF_CLIENTMASK);
    assert_eq!(meta[1].single_client, 0b0010);
    assert_eq!(meta[1].client_mask, 1u64 << 40);
    assert!(!meta[1].snapshot_callback);
}

#[test]
fn svf_singleclient_matches_wet_wire_bits_for_arty_and_airstrike_messages() {
    // W:ET / ET:Legacy `q_shared.h` (`G_GlobalClientEvent` sets `SVF_BROADCAST | SVF_SINGLECLIENT`
    // = `0x0820` on `EV_ARTYMESSAGE` / `EV_AIRSTRIKEMESSAGE`, while `0x0100` is `SVF_NOFOOTSTEPS`).
    assert_eq!(SVF_NOCLIENT, 0x0000_0001);
    assert_eq!(SVF_BROADCAST, 0x0000_0020);
    assert_eq!(SVF_SINGLECLIENT, 0x0000_0800);
    assert_eq!(SVF_NOTSINGLECLIENT, 0x0000_2000);
    assert_eq!(SVF_BROADCAST | SVF_SINGLECLIENT, 0x0000_0820);

    let mut ents = [zeroed_shared_entity(), zeroed_shared_entity()];
    ents[1].s.number = 1;
    ents[1].r.linked = 1;
    ents[1].r.sv_flags = 0x0820; // `G_GlobalClientEvent` (`SVF_BROADCAST | SVF_SINGLECLIENT`)
    ents[1].r.single_client = 2;

    let host = NativeGameHost {
        path: PathBuf::new(),
        loaded: None,
        host_ctx: NativeHostContext {
            located: LocatedGameData {
                gentities: ents.as_ptr() as usize,
                num_gentities: ents.len(),
                gentity_size: std::mem::size_of::<CSharedEntity>(),
                clients: 0,
                client_size: 0,
            },
            ..NativeHostContext::default()
        },
        fatal_error: None,
    };

    let world = IbspCollisionWorld::empty();
    let for_caller = host.snapshot_entities_for_client(2, Vec3::ZERO, &world);
    assert_eq!(for_caller.len(), 1);
    assert_eq!(for_caller[0].number, 1);

    let for_other = host.snapshot_entities_for_client(0, Vec3::ZERO, &world);
    assert!(for_other.is_empty());
}

#[test]
fn qagame_library_candidates_contains_primary_name() {
    let candidates = qagame_library_candidates();
    assert!(!candidates.is_empty());
    assert!(candidates.contains(&qagame_library_name()));
}

#[test]
fn botlib_user_command_and_ea_command_invoke_reentrant_vm_callbacks() {
    use std::cell::RefCell;

    use super::ffi_types::CUserCmd;

    thread_local! {
        static RECORDED_THINK: RefCell<Vec<(i32, i32, i8, u8)>> =
            const { RefCell::new(Vec::new()) };
        static RECORDED_CMDS: RefCell<Vec<(i32, Vec<String>)>> =
            const { RefCell::new(Vec::new()) };
        static RECORDED_USERINFO: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }

    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn fake_bot_vm_main(
        cmd: c_int,
        arg0: c_int,
        _a1: c_int,
        _a2: c_int,
        _a3: c_int,
        _a4: c_int,
        _a5: c_int,
        _a6: c_int,
        _a7: c_int,
        _a8: c_int,
        _a9: c_int,
        _a10: c_int,
        _a11: c_int,
    ) -> isize {
        if cmd == GameExport::ClientThink as c_int {
            let mut ucmd = CUserCmd::default();
            // SAFETY: Valid `G_GET_USERCMD` call inside active `vmMain` context.
            unsafe {
                etgold_qagame_syscall(
                    game_import::G_GET_USERCMD,
                    arg0,
                    std::ptr::from_mut(&mut ucmd),
                );
            }
            RECORDED_THINK.with(|cell| {
                cell.borrow_mut()
                    .push((arg0, ucmd.server_time, ucmd.forwardmove, ucmd.buttons));
            });
        } else if cmd == GameExport::ClientCommand as c_int {
            // SAFETY: Valid `G_ARGC` / `G_ARGV` calls inside active `vmMain` context.
            let argc = unsafe { etgold_qagame_syscall(game_import::G_ARGC) } as usize;
            let mut argv = Vec::with_capacity(argc);
            for i in 0..argc {
                let mut buf = [0u8; 64];
                // SAFETY: `buf` is writable for 64 bytes per `G_ARGV`.
                unsafe {
                    etgold_qagame_syscall(
                        game_import::G_ARGV,
                        i as c_int,
                        buf.as_mut_ptr(),
                        buf.len() as c_int,
                    );
                }
                let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                argv.push(String::from_utf8_lossy(&buf[..nul]).into_owned());
            }
            RECORDED_CMDS.with(|cell| cell.borrow_mut().push((arg0, argv)));
        } else if cmd == GameExport::ClientUserinfoChanged as c_int {
            RECORDED_USERINFO.with(|cell| cell.borrow_mut().push(arg0));
        }
        0
    }

    RECORDED_THINK.with(|c| c.borrow_mut().clear());
    RECORDED_CMDS.with(|c| c.borrow_mut().clear());
    RECORDED_USERINFO.with(|c| c.borrow_mut().clear());

    let mut engine = MockEngine::new(IbspCollisionWorld::empty());
    engine.active_bots.push(4);
    engine.cmd_args = CmdArgs::tokenize("outer_cmd keep_me");
    let mut host = NativeHostContext::default();

    let _guard = ActiveCallGuard::install_with_vm(&mut engine, &mut host, Some(fake_bot_vm_main));

    let bot_ucmd = CUserCmd {
        server_time: 12_350,
        buttons: 1,
        forwardmove: 127,
        angles: [100, 200, 0],
        ..CUserCmd::default()
    };
    let inactive_ucmd = CUserCmd {
        server_time: 12_400,
        forwardmove: 64,
        ..CUserCmd::default()
    };
    let ea_team = b"team b 1 8\0";
    let ea_userinfo = b"userinfo \"\\name\\^o[BOT]^7Beelz\"\0";
    let ea_disconnect = b"disconnect\0";
    let mut console_buf = [b'X'; 32];

    // SAFETY: Valid variadic syscall arguments under `ActiveCallGuard`.
    let (setup_ret, shutdown_ret, console_ret) = unsafe {
        etgold_qagame_syscall(
            game_import::BOTLIB_USER_COMMAND,
            4 as c_int,
            std::ptr::from_ref(&bot_ucmd),
        );
        etgold_qagame_syscall(
            game_import::BOTLIB_USER_COMMAND,
            9 as c_int,
            std::ptr::from_ref(&inactive_ucmd),
        );
        etgold_qagame_syscall(game_import::BOTLIB_EA_COMMAND, 4 as c_int, ea_team.as_ptr());
        etgold_qagame_syscall(
            game_import::BOTLIB_EA_COMMAND,
            4 as c_int,
            ea_userinfo.as_ptr(),
        );
        etgold_qagame_syscall(
            game_import::BOTLIB_EA_COMMAND,
            4 as c_int,
            ea_disconnect.as_ptr(),
        );
        let s = etgold_qagame_syscall(game_import::BOTLIB_SETUP);
        let d = etgold_qagame_syscall(game_import::BOTLIB_SHUTDOWN);
        let m = etgold_qagame_syscall(
            game_import::BOTLIB_GET_CONSOLE_MESSAGE,
            4 as c_int,
            console_buf.as_mut_ptr(),
            console_buf.len() as c_int,
        );
        (s, d, m)
    };
    drop(_guard);

    assert_eq!(setup_ret, 0);
    assert_eq!(shutdown_ret, -1);
    assert_eq!(console_ret, 0);
    assert_eq!(console_buf[0], 0);

    RECORDED_THINK.with(|cell| {
        assert_eq!(*cell.borrow(), vec![(4, 12_350, 127, 1)]);
    });
    RECORDED_CMDS.with(|cell| {
        assert_eq!(
            *cell.borrow(),
            vec![(
                4,
                vec![
                    "team".to_owned(),
                    "b".to_owned(),
                    "1".to_owned(),
                    "8".to_owned()
                ]
            )]
        );
    });
    RECORDED_USERINFO.with(|cell| {
        assert_eq!(*cell.borrow(), vec![4]);
    });
    assert_eq!(
        engine.userinfos.get(&4).map(String::as_str),
        Some("\\name\\^o[BOT]^7Beelz")
    );
    assert_eq!(engine.dropped_clients, vec![(4, "disconnected".to_owned())]);
    // Outer command args must be restored after re-entrant `BOTLIB_EA_COMMAND`.
    assert_eq!(engine.cmd_args.argv(0), "outer_cmd");
    assert_eq!(engine.cmd_args.argv(1), "keep_me");
}
