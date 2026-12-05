/*
 * True C variadic `qagame` syscall trampoline and guarded `vmMain` unwind wrapper (#59).
 *
 * W:ET / ET:Legacy `qagame` libraries expect `dllEntry` to receive a variadic C function pointer
 * `intptr_t (*syscall)(intptr_t cmd, ...)`, and expect `vmMain(int cmd, int arg0, ..., int arg11)`
 * to unwind out of `trap_Error` (`G_ERROR`, marked `noreturn` in game headers) without ever
 * returning to the C caller.
 *
 * This shim:
 * 1. Extracts the exact argument count and C types per `gameImport_t` / `BOTLIB_*` / `vm_ext.h`
 *    syscall via `va_arg` into an `intptr_t args[16]` buffer before invoking the Rust dispatcher
 *    `etgold_qagame_dispatch`, eliminating fixed-arity variadic ABI UB (critical on Apple ARM64).
 * 2. Wraps `vmMain` calls in a thread-local `sigsetjmp`/`setjmp` stack (`etgold_vm_call_guarded`).
 *    On `G_ERROR`, Rust records the error, sets `*out_fatal = 1`, and returns normally so every
 *    Rust local drops cleanly; this C trampoline then `longjmp`s back to `etgold_vm_call_guarded`.
 */

#if !defined(_WIN32) && !defined(_POSIX_C_SOURCE)
#define _POSIX_C_SOURCE 200809L
#endif

#include <setjmp.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

#if defined(_MSC_VER)
#define ETGOLD_TLS __declspec(thread)
#elif defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
#define ETGOLD_TLS _Thread_local
#else
#define ETGOLD_TLS __thread
#endif

#if defined(_WIN32)
typedef jmp_buf etgold_jmp_buf;
#define ETGOLD_SETJMP(env) setjmp(env)
#define ETGOLD_LONGJMP(env, val) longjmp((env), (val))
#else
typedef sigjmp_buf etgold_jmp_buf;
#define ETGOLD_SETJMP(env) sigsetjmp((env), 0)
#define ETGOLD_LONGJMP(env, val) siglongjmp((env), (val))
#endif

#define ETGOLD_MAX_VM_DEPTH 16

typedef struct {
    etgold_jmp_buf env;
} etgold_vm_frame_t;

static ETGOLD_TLS etgold_vm_frame_t etgold_vm_stack[ETGOLD_MAX_VM_DEPTH];
static ETGOLD_TLS int etgold_vm_depth = 0;

typedef intptr_t (*etgold_vm_main_fn)(
    int cmd,
    int arg0,
    int arg1,
    int arg2,
    int arg3,
    int arg4,
    int arg5,
    int arg6,
    int arg7,
    int arg8,
    int arg9,
    int arg10,
    int arg11
);

extern intptr_t etgold_qagame_dispatch(
    intptr_t cmd,
    const intptr_t *args,
    size_t nargs,
    int *out_fatal
);

/* Invoke `vm_main(cmd, args[0..12])` under a thread-local `setjmp` guard.
 * Returns 1 on normal return (writing the return value to `*out_result`), or 0 if `G_ERROR`
 * unwound via `longjmp` (or if arguments / nesting depth were invalid). */
int etgold_vm_call_guarded(
    etgold_vm_main_fn vm_main,
    int cmd,
    const int *args,
    intptr_t *out_result
) {
    if (vm_main == NULL || args == NULL || out_result == NULL) {
        return 0;
    }
    if (etgold_vm_depth < 0 || etgold_vm_depth >= ETGOLD_MAX_VM_DEPTH) {
        return 0;
    }

    if (ETGOLD_SETJMP(etgold_vm_stack[etgold_vm_depth].env) != 0) {
        if (etgold_vm_depth > 0) {
            etgold_vm_depth -= 1;
        }
        *out_result = 0;
        return 0;
    }

    etgold_vm_depth += 1;

    intptr_t ret = vm_main(
        cmd,
        args[0],
        args[1],
        args[2],
        args[3],
        args[4],
        args[5],
        args[6],
        args[7],
        args[8],
        args[9],
        args[10],
        args[11]
    );

    if (etgold_vm_depth > 0) {
        etgold_vm_depth -= 1;
    }
    *out_result = ret;
    return 1;
}

#define ARG_PTR(i)  (args[(i)] = (intptr_t)va_arg(ap, void *))
#define ARG_INT(i)  (args[(i)] = (intptr_t)va_arg(ap, int))
#define ARG_LONG(i) (args[(i)] = (intptr_t)va_arg(ap, long))
#define ARG_SIZE(i) (args[(i)] = (intptr_t)va_arg(ap, size_t))
#define ARG_IPTR(i) (args[(i)] = va_arg(ap, intptr_t))

/* Variadic syscall entry point registered via `qagame`'s `dllEntry`. */
intptr_t etgold_qagame_syscall(intptr_t cmd, ...) {
    intptr_t args[16] = {0};
    size_t nargs = 0;
    va_list ap;
    va_start(ap, cmd);

    switch (cmd) {
        /* 0: G_PRINT(const char *fmt) */
        case 0:
        /* 1: G_ERROR(const char *fmt) */
        case 1:
        /* 4: G_CVAR_UPDATE(vmCvar_t *vmCvar) */
        case 4:
        /* 6: G_CVAR_VARIABLE_INTEGER_VALUE(const char *var_name) */
        case 6:
        /* 32: G_LINKENTITY(gentity_t *ent) */
        case 32:
        /* 33: G_UNLINKENTITY(gentity_t *ent) */
        case 33:
        /* 43: G_REAL_TIME(qtime_t *qtime) */
        case 43:
        /* 44: G_SNAPVECTOR(float *v) */
        case 44:
        /* 48: G_REGISTERTAG(const char *filename) */
        case 48:
        /* 579: BOTLIB_PC_LOAD_SOURCE(const char *filename) */
        case 579:
        /* 701: G_DEMOSUPPORT(const char *cmd) */
        case 701:
            ARG_PTR(0);
            nargs = 1;
            break;

        /* 2: G_MILLISECONDS() */
        case 2:
        /* 9: G_ARGC() */
        case 9:
        /* 200: BOTLIB_SETUP() */
        case 200:
        /* 201: BOTLIB_SHUTDOWN() */
        case 201:
            nargs = 0;
            break;

        /* 3: G_CVAR_REGISTER(vmCvar_t *vmCvar, const char *varName, const char *defaultValue, int flags) */
        case 3:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_PTR(2);
            ARG_INT(3);
            nargs = 4;
            break;

        /* 5: G_CVAR_SET(const char *var_name, const char *value) */
        case 5:
        /* 14: G_FS_RENAME(const char *from, const char *to) */
        case 14:
        /* 25: G_SET_BRUSH_MODEL(gentity_t *ent, const char *name) */
        case 25:
        /* 28: G_IN_PVS(const vec3_t p1, const vec3_t p2) */
        case 28:
        /* 29: G_IN_PVS_IGNORE_PORTALS(const vec3_t p1, const vec3_t p2) */
        case 29:
        /* 109: G_PERPENDICULARVECTOR(vec3_t dst, const vec3_t src) */
        case 109:
        /* 202: BOTLIB_LIBVAR_SET(const char *var_name, const char *value) */
        case 202:
        /* 704: G_CVAR_SETDESCRIPTION(const char *cvarName, const char *description) */
        case 704:
            ARG_PTR(0);
            ARG_PTR(1);
            nargs = 2;
            break;

        /* 7: G_CVAR_VARIABLE_STRING_BUFFER(const char *var_name, char *buffer, int bufsize) */
        case 7:
        /* 8: G_CVAR_LATCHED_VARIABLE_STRING_BUFFER(const char *var_name, char *buffer, int bufsize) */
        case 8:
        /* 11: G_FS_FOPEN_FILE(const char *qpath, fileHandle_t *f, fsMode_t mode) */
        case 11:
        /* 203: BOTLIB_LIBVAR_GET(const char *var_name, char *value, int size) */
        case 203:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_INT(2);
            nargs = 3;
            break;

        /* 10: G_ARGV(int n, char *buffer, int bufferLength) */
        case 10:
        /* 21: G_GET_CONFIGSTRING(int num, char *buffer, int bufferSize) */
        case 21:
        /* 22: G_GET_USERINFO(int num, char *buffer, int bufferSize) */
        case 22:
        /* 210: BOTLIB_GET_CONSOLE_MESSAGE(int client, char *message, int size) */
        case 210:
        /* 585: G_SENDMESSAGE(int clientNum, char *buf, int buflen) */
        case 585:
            ARG_INT(0);
            ARG_PTR(1);
            ARG_INT(2);
            nargs = 3;
            break;

        /* 12: G_FS_READ(void *buffer, int len, fileHandle_t f) */
        case 12:
        /* 13: G_FS_WRITE(const void *buffer, int len, fileHandle_t f) */
        case 13:
            ARG_PTR(0);
            ARG_INT(1);
            ARG_INT(2);
            nargs = 3;
            break;

        /* 15: G_FS_FCLOSE_FILE(fileHandle_t f) */
        case 15:
        /* 36: G_BOT_ALLOCATE_CLIENT(int clientNum) */
        case 36:
        /* 37: G_BOT_FREE_CLIENT(int clientNum) */
        case 37:
        /* 42: G_DEBUG_POLYGON_DELETE(int id) */
        case 42:
        /* 50: G_GET_SOUND_LENGTH(sfxHandle_t sfxHandle) */
        case 50:
        /* 103: G_SIN(int x) */
        case 103:
        /* 104: G_COS(int x) */
        case 104:
        /* 106: G_SQRT(int x) */
        case 106:
        /* 110: G_FLOOR(int x) */
        case 110:
        /* 111: G_CEIL(int x) */
        case 111:
        /* 580: BOTLIB_PC_FREE_SOURCE(int handle) */
        case 580:
        /* 583: BOTLIB_PC_UNREAD_TOKEN(int handle) */
        case 583:
        /* 586: G_MESSAGESTATUS(int clientNum) */
        case 586:
        /* 702: G_SNAPSHOT_CALLBACK_EXT(int enabled) */
        case 702:
        /* 707: TRAP_FS_TELL(fileHandle_t f) */
        case 707:
            ARG_INT(0);
            nargs = 1;
            break;

        /* 16: G_SEND_CONSOLE_COMMAND(int exec_when, const char *text) */
        case 16:
        /* 19: G_SEND_SERVER_COMMAND(int entityNum, const char *text) */
        case 19:
        /* 20: G_SET_CONFIGSTRING(int num, const char *string) */
        case 20:
        /* 23: G_SET_USERINFO(int num, const char *buffer) */
        case 23:
        /* 38: G_GET_USERCMD(int clientNum, usercmd_t *cmd) */
        case 38:
        /* 211: BOTLIB_USER_COMMAND(int clientNum, usercmd_t *ucmd) */
        case 211:
        /* 407: BOTLIB_EA_COMMAND(int clientNum, const char *command) */
        case 407:
        /* 581: BOTLIB_PC_READ_TOKEN(int handle, pc_token_t *pc_token) */
        case 581:
            ARG_INT(0);
            ARG_PTR(1);
            nargs = 2;
            break;

        /* 17: G_LOCATE_GAME_DATA(gentity_t *gEnts, int numGEntities, int sizeofGEntity_t, playerState_t *clients, int sizeofGClient) */
        case 17:
            ARG_PTR(0);
            ARG_INT(1);
            ARG_INT(2);
            ARG_PTR(3);
            ARG_INT(4);
            nargs = 5;
            break;

        /* 18: G_DROP_CLIENT(int clientNum, const char *reason, int length) */
        case 18:
            ARG_INT(0);
            ARG_PTR(1);
            ARG_INT(2);
            nargs = 3;
            break;

        /* 24: G_GET_SERVERINFO(char *buffer, int bufferSize) */
        case 24:
        /* 27: G_POINT_CONTENTS(const vec3_t point, int passEntityNum) */
        case 27:
        /* 30: G_ADJUST_AREA_PORTAL_STATE(gentity_t *ent, qboolean open) */
        case 30:
        /* 39: G_GET_ENTITY_TOKEN(char *buffer, int bufferSize) */
        case 39:
        /* 49: G_REGISTERSOUND(const char *sample, qboolean compressed) */
        case 49:
        /* 112: G_TESTPRINTINT(char *string, int i) */
        case 112:
        /* 113: G_TESTPRINTFLOAT(char *string, int f) */
        case 113:
            ARG_PTR(0);
            ARG_INT(1);
            nargs = 2;
            break;

        /* 26: G_TRACE(trace_t *results, const vec3_t start, const vec3_t mins, const vec3_t maxs, const vec3_t end, int passEntityNum, int contentmask) */
        case 26:
        /* 45: G_TRACECAPSULE(trace_t *results, const vec3_t start, const vec3_t mins, const vec3_t maxs, const vec3_t end, int passEntityNum, int contentmask) */
        case 45:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_PTR(2);
            ARG_PTR(3);
            ARG_PTR(4);
            ARG_INT(5);
            ARG_INT(6);
            nargs = 7;
            break;

        /* 31: G_AREAS_CONNECTED(int area1, int area2) */
        case 31:
        /* 105: G_ATAN2(int y, int x) */
        case 105:
            ARG_INT(0);
            ARG_INT(1);
            nargs = 2;
            break;

        /* 34: G_ENTITIES_IN_BOX(const vec3_t mins, const vec3_t maxs, int *list, int maxcount) */
        case 34:
        /* 40: G_FS_GETFILELIST(const char *path, const char *extension, char *listbuf, int bufsize) */
        case 40:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_PTR(2);
            ARG_INT(3);
            nargs = 4;
            break;

        /* 35: G_ENTITY_CONTACT(const vec3_t mins, const vec3_t maxs, const gentity_t *ent) */
        case 35:
        /* 46: G_ENTITY_CONTACTCAPSULE(const vec3_t mins, const vec3_t maxs, const gentity_t *ent) */
        case 46:
        /* 107: G_MATRIXMULTIPLY(float in1[3][3], float in2[3][3], float out[3][3]) */
        case 107:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_PTR(2);
            nargs = 3;
            break;

        /* 41: G_DEBUG_POLYGON_CREATE(int color, int numPoints, vec3_t *points) */
        case 41:
            ARG_INT(0);
            ARG_INT(1);
            ARG_PTR(2);
            nargs = 3;
            break;

        /* 47: G_GETTAG(int clientNum, int tagFileNumber, char *tagName, orientation_t *or) */
        case 47:
            ARG_INT(0);
            ARG_INT(1);
            ARG_PTR(2);
            ARG_PTR(3);
            nargs = 4;
            break;

        /* 100: G_MEMSET(void *dest, int c, size_t count) */
        case 100:
            ARG_PTR(0);
            ARG_INT(1);
            ARG_SIZE(2);
            nargs = 3;
            break;

        /* 101: G_MEMCPY(void *dest, const void *src, size_t count) */
        case 101:
        /* 102: G_STRNCPY(char *dest, const char *src, size_t count) */
        case 102:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_SIZE(2);
            nargs = 3;
            break;

        /* 108: G_ANGLEVECTORS(const vec3_t angles, vec3_t forward, vec3_t right, vec3_t up) */
        case 108:
            ARG_PTR(0);
            ARG_PTR(1);
            ARG_PTR(2);
            ARG_PTR(3);
            nargs = 4;
            break;

        /* 582: BOTLIB_PC_SOURCE_FILE_AND_LINE(int handle, char *filename, int *line) */
        case 582:
        /* 584: G_PB_STAT_REPORT(int clientNum, char *category, char *values) */
        case 584:
            ARG_INT(0);
            ARG_PTR(1);
            ARG_PTR(2);
            nargs = 3;
            break;

        /* 700: TRAP_GETVALUE(char *value, int valueSize, const char *key) */
        case 700:
            ARG_PTR(0);
            ARG_INT(1);
            ARG_PTR(2);
            nargs = 3;
            break;

        /* 703: G_SNAPSHOT_SETCLIENTMASK(int entityNum, intptr_t mask) */
        case 703:
            ARG_INT(0);
            ARG_IPTR(1);
            nargs = 2;
            break;

        /* 705: TRAP_SET_USERCMD_VALUE(int userCmdValue, int flags, int sensitivityScale, int mpIdentClient) */
        case 705:
            ARG_INT(0);
            ARG_INT(1);
            ARG_INT(2);
            ARG_INT(3);
            nargs = 4;
            break;

        /* 706: TRAP_FS_SEEK(fileHandle_t f, long offset, int origin) */
        case 706:
            ARG_INT(0);
            ARG_LONG(1);
            ARG_INT(2);
            nargs = 3;
            break;

        default:
            nargs = 0;
            break;
    }

    va_end(ap);

    int fatal = 0;
    intptr_t ret = etgold_qagame_dispatch(cmd, args, nargs, &fatal);
    if (fatal != 0 && etgold_vm_depth > 0) {
        ETGOLD_LONGJMP(etgold_vm_stack[etgold_vm_depth - 1].env, 1);
    }
    return ret;
}

#undef ARG_PTR
#undef ARG_INT
#undef ARG_LONG
#undef ARG_SIZE
#undef ARG_IPTR
