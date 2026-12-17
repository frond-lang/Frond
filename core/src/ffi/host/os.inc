// @include stdlib.h
// @include string.h
// @include io.h
// @include windows.h
// @include unistd.h
// @include process.h
// @include direct.h
// @include sys/wait.h
// @include spawn.h
// @include fcntl.h
// @include signal.h
// @include sys/statvfs.h
// @include stdint.h
// @binding __os_env_get_into
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wkey = frond_utf8_to_utf16(key_data, key_len);
        if (!wkey) return 0;
        DWORD wcap = GetEnvironmentVariableW(wkey, NULL, 0);
        if (wcap == 0) {
            DWORD err = GetLastError();
            free(wkey);
            return err == ERROR_ENVVAR_NOT_FOUND ? -1 : 0;
        }
        wchar_t* wval = (wchar_t*)malloc(sizeof(wchar_t) * (size_t)wcap);
        if (!wval) { free(wkey); return 0; }
        DWORD wn = GetEnvironmentVariableW(wkey, wval, wcap);
        free(wkey);
        if (wn == 0 || wn >= wcap) { free(wval); return 0; }
        int64_t n = frond_utf16_to_utf8_into(wval, (char*)buf_data, buf_len);
        free(wval);
        if (n == -1) return -2;  // buffer too small (keep -2 contract)
        if (n < 0) return 0;     // conversion failure
        return n;
    #else
        const char* v = getenv(key_data);
        if (!v) return -1;
        size_t n = strlen(v);
        if (n > buf_len) return -2;
        memcpy(buf_data, v, n);
        return (int64_t)n;
    #endif

// @binding __os_env_set
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wkey = frond_utf8_to_utf16(key_data, key_len);
        wchar_t* wval = frond_utf8_to_utf16(value_data, value_len);
        if (!wkey || !wval) { free(wkey); free(wval); return -1; }
        int rc = _wputenv_s(wkey, wval);
        free(wkey); free(wval);
        return rc == 0 ? 0 : -1;
    #else
        return setenv(key_data, value_data, 1) == 0 ? 0 : -1;
    #endif

// @binding __os_env_remove
    #if defined(_WIN32) || defined(_WIN64)
        // Setting an empty value removes the variable on Windows
        wchar_t* wkey = frond_utf8_to_utf16(key_data, key_len);
        if (!wkey) return -1;
        int rc = _wputenv_s(wkey, L"");
        free(wkey);
        return rc == 0 ? 0 : -1;
    #else
        return unsetenv(key_data) == 0 ? 0 : -1;
    #endif

// @binding __os_is_tty
    #if defined(_WIN32) || defined(_WIN64)
        // _isatty misclassifies ANY character device (NUL, printers) as a tty.
        // Only real consoles support GetConsoleMode — use that as the test.
        HANDLE h = (HANDLE)_get_osfhandle(fd);
        DWORD mode;
        return GetConsoleMode(h, &mode) ? 1 : 0;
    #else
        return isatty(fd);
    #endif

// @binding __os_getpid
    #if defined(_WIN32) || defined(_WIN64)
        return (int64_t)GetCurrentProcessId();
    #else
        return (int64_t)getpid();
    #endif

// @binding __os_exit
    exit(code);

// @binding __os_cwd_into
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wide = _wgetcwd(NULL, 0);
        if (!wide) return -1;
        int64_t n = frond_utf16_to_utf8_into(wide, (char*)buf_data, buf_len);
        free(wide);
        if (n == -1) return -2;
        return n < 0 ? -1 : n;
    #else
        if (getcwd((char*)buf_data, buf_len) == NULL) return -1;
        return (int64_t)strlen((const char*)buf_data);
    #endif

// @binding __os_set_cwd
    #if defined(_WIN32) || defined(_WIN64)
        return _chdir(path_data) == 0 ? 0 : -1;
    #else
        return chdir(path_data) == 0 ? 0 : -1;
    #endif

// @binding __os_hostname_into
    #if defined(_WIN32) || defined(_WIN64)
        // Wide bridge: GetComputerNameA re-encodes through the active ANSI
        // code page, mangling non-ASCII hostnames. NetBIOS names cap far
        // below 256 chars, so a stack buffer is enough.
        wchar_t wname[256];
        DWORD wn = (DWORD)(sizeof(wname) / sizeof(wchar_t));
        if (!GetComputerNameW(wname, &wn)) return -1;
        int64_t bytes = frond_utf16_to_utf8_into(wname, (char*)buf_data, buf_len);
        if (bytes == -1) return -2;
        if (bytes < 0) return -1;
        return bytes;
    #else
        if (gethostname((char*)buf_data, buf_len) != 0) return -1;
        return (int64_t)strlen((char*)buf_data);
    #endif

// @binding __os_platform_into
    #if defined(_WIN32) || defined(_WIN64)
        const char* s = "windows";
    #elif defined(__APPLE__)
        const char* s = "macos";
    #elif defined(__linux__)
        const char* s = "linux";
    #else
        const char* s = "unknown";
    #endif
        size_t n = strlen(s);
        if (n >= buf_len) return -2;
        memcpy(buf_data, s, n);
        return (int64_t)n;

// @binding __os_arch_into
    #if defined(_M_X64) || defined(__x86_64__)
        const char* s = "x86_64";
    #elif defined(_M_ARM64) || defined(__aarch64__)
        const char* s = "aarch64";
    #elif defined(_M_IX86) || defined(__i386__)
        const char* s = "x86";
    #elif defined(_M_ARM) || defined(__arm__)
        const char* s = "arm";
    #else
        const char* s = "unknown";
    #endif
        size_t n = strlen(s);
        if (n >= buf_len) return -2;
        memcpy(buf_data, s, n);
        return (int64_t)n;

// @binding __os_system
    #if defined(_WIN32) || defined(_WIN64)
        return system(cmd_data);
    #else
        int st = system(cmd_data);
        if (st == -1) return -1;
        if (WIFEXITED(st)) return WEXITSTATUS(st);
        return -1;
    #endif

// @binding __os_arg_count
    extern int frond_runtime_argc(void);
    return frond_runtime_argc();

// @binding __os_arg_get_into
    extern int frond_runtime_argc(void);
    extern const unsigned char* frond_runtime_arg_ptr(int i);
    extern size_t frond_runtime_arg_len(int i);
    if (i < 0 || i >= frond_runtime_argc()) return -1;
    size_t n = frond_runtime_arg_len(i);
    if (n >= buf_len) return -2;
    const unsigned char* p = frond_runtime_arg_ptr(i);
    if (n > 0 && p) memcpy(buf_data, p, n);
    return (int64_t)n;

// @binding __os_env_vars_count
    #if defined(_WIN32) || defined(_WIN64)
        LPWCH block = GetEnvironmentStringsW();
        if (!block) return 0;
        int64_t count = 0;
        for (LPWCH p = block; *p; p += wcslen(p) + 1) {
            if (*p != L'=') count++;  // skip Windows' leading-'=' pseudo entries
        }
        FreeEnvironmentStringsW(block);
        return count;
    #else
        extern char** environ;
        int64_t count = 0;
        for (char** e = environ; *e; e++) count++;
        return count;
    #endif

// @binding __os_env_var_get_into
    #if defined(_WIN32) || defined(_WIN64)
        LPWCH block = GetEnvironmentStringsW();
        if (!block) return -1;
        int64_t idx = 0;
        int64_t result = -1;
        for (LPWCH p = block; *p; p += wcslen(p) + 1) {
            if (*p == L'=') continue;
            if (idx == (int64_t)i) {
                int64_t n = frond_utf16_to_utf8_into(p, (char*)buf_data, buf_len);
                if (n == -1) { result = -2; break; }  // buffer too small
                if (n < 0) { result = 0; break; }     // conversion failure
                result = n;
                break;
            }
            idx++;
        }
        FreeEnvironmentStringsW(block);
        return result;
    #else
        extern char** environ;
        int64_t idx = 0;
        for (char** e = environ; *e; e++) {
            if (idx == (int64_t)i) {
                size_t n = strlen(*e);
                if (n >= buf_len) return -2;
                memcpy(buf_data, *e, n);
                return (int64_t)n;
            }
            idx++;
        }
        return -1;
    #endif

// @binding __os_tmp_dir_into
    #if defined(_WIN32) || defined(_WIN64)
        // Wide bridge: GetTempPathA emits ANSI code-page bytes — a non-ASCII
        // username (TEMP lives under the profile) yields a mojibake path.
        // GetTempPathW never returns more than MAX_PATH(+1) wchars.
        wchar_t wpath[262];
        DWORD wn = GetTempPathW((DWORD)(sizeof(wpath) / sizeof(wchar_t)), wpath);
        if (wn == 0 || wn >= (DWORD)(sizeof(wpath) / sizeof(wchar_t))) return -2;
        while (wn > 1 && wpath[wn-1] == L'\\') wn--;  // strip trailing separator
        wpath[wn] = 0;
        int64_t bytes = frond_utf16_to_utf8_into(wpath, (char*)buf_data, buf_len);
        if (bytes == -1) return -2;
        if (bytes < 0) return -1;
        return bytes;
    #else
        const char* s = getenv("TMPDIR");
        if (!s || !*s) s = "/tmp";
        size_t n = strlen(s);
        if (n >= buf_len) return -2;
        memcpy(buf_data, s, n);
        return (int64_t)n;
    #endif

// @binding __os_home_dir_into
    #if defined(_WIN32) || defined(_WIN64)
        const char* s = getenv("USERPROFILE");
    #else
        const char* s = getenv("HOME");
    #endif
    if (!s) return -1;
    size_t n = strlen(s);
    if (n >= buf_len) return -2;
    memcpy(buf_data, s, n);
    return (int64_t)n;

// @binding __os_user_name_into
    #if defined(_WIN32) || defined(_WIN64)
        const char* s = getenv("USERNAME");
    #else
        const char* s = getenv("USER");
        if (!s || !*s) s = getenv("LOGNAME");
    #endif
    if (!s) return -1;
    size_t n = strlen(s);
    if (n >= buf_len) return -2;
    memcpy(buf_data, s, n);
    return (int64_t)n;

// @binding __os_spawn
    // Append one MSVCRT-quoted argument to cmd at w (macro emitted once per file).
    #define FROND_APPEND_ARG(cmd, w, sd, sl) do { \
        int frond_q_ = 0; \
        for (size_t frond_k_ = 0; frond_k_ < (sl); frond_k_++) { \
            char frond_c_ = (sd)[frond_k_]; \
            if (frond_c_ == ' ' || frond_c_ == '\t' || frond_c_ == '"') { frond_q_ = 1; break; } \
        } \
        if ((w) > 0) (cmd)[(w)++] = ' '; \
        if (frond_q_) (cmd)[(w)++] = '"'; \
        size_t frond_bs_ = 0; \
        for (size_t frond_k_ = 0; frond_k_ < (sl); frond_k_++) { \
            char frond_c_ = (sd)[frond_k_]; \
            if (frond_c_ == '\\') { frond_bs_++; continue; } \
            if (frond_c_ == '"') { \
                for (size_t frond_b_ = 0; frond_b_ < frond_bs_ * 2; frond_b_++) (cmd)[(w)++] = '\\'; \
                (cmd)[(w)++] = '\\'; (cmd)[(w)++] = '"'; \
            } else { \
                for (size_t frond_b_ = 0; frond_b_ < frond_bs_; frond_b_++) (cmd)[(w)++] = '\\'; \
                (cmd)[(w)++] = frond_c_; \
            } \
            frond_bs_ = 0; \
        } \
        if (frond_q_) { \
            for (size_t frond_b_ = 0; frond_b_ < frond_bs_ * 2; frond_b_++) (cmd)[(w)++] = '\\'; \
            (cmd)[(w)++] = '"'; \
        } \
    } while (0)
    // Shared pre-scan: count NUL-separated segments + total bytes
    // (Windows worst case: every byte doubles when quoted/escaped).
    size_t argc = 0;
    size_t blob_bytes = 0;
    for (size_t i = 0; i < args_blob_len; ) {
        size_t seg = 0;
        while (i + seg < args_blob_len && args_blob_data[i + seg] != 0) seg++;
        argc++;
        blob_bytes += seg;
        i += seg + 1;
    }
    #if defined(_WIN32) || defined(_WIN64)
        size_t cmd_cap = program_len * 2 + 3 + blob_bytes * 2 + argc * 4 + 1;
        char* cmd = (char*)malloc(cmd_cap);
        if (!cmd) return 0;
        size_t w = 0;
        FROND_APPEND_ARG(cmd, w, program_data, program_len);
        for (size_t i = 0; i < args_blob_len; ) {
            size_t seg = 0;
            while (i + seg < args_blob_len && args_blob_data[i + seg] != 0) seg++;
            if (seg > 0) FROND_APPEND_ARG(cmd, w, (const char*)(args_blob_data + i), seg);
            i += seg + 1;
        }
        cmd[w] = 0;
        // Wide-char bridge: the UTF-8 command line / cwd / env block cross the
        // boundary here so CreateProcessW receives true UTF-16 and non-ASCII
        // program names, arguments, directories, and variables survive intact.
        wchar_t* wcmd = frond_utf8_to_utf16(cmd, w);
        free(cmd);
        if (!wcmd) return 0;
        wchar_t* wdir = NULL;
        if (cwd_len > 0) {
            wdir = frond_utf8_to_utf16(cwd_data, cwd_len);
            if (!wdir) { free(wcmd); return 0; }
        }
        wchar_t* wenv = NULL;
        if (env_blob_len > 0) {
            // UTF-8 NUL-separated blob -> UTF-16 double-NUL block.
            size_t segs = 1;
            for (size_t i = 0; i < env_blob_len; i++) if (env_blob_data[i] == 0) segs++;
            size_t wcap = env_blob_len + segs * 2 + 2;
            wenv = (wchar_t*)malloc(sizeof(wchar_t) * wcap);
            if (!wenv) { free(wcmd); free(wdir); return 0; }
            size_t wo = 0, i = 0;
            while (i < env_blob_len) {
                size_t seg = 0;
                while (i + seg < env_blob_len && env_blob_data[i + seg] != 0) seg++;
                if (seg > 0) {
                    wchar_t* ws = frond_utf8_to_utf16((const char*)(env_blob_data + i), seg);
                    if (!ws) { free(wcmd); free(wdir); free(wenv); return 0; }
                    for (size_t k = 0; ws[k]; k++) wenv[wo++] = ws[k];
                    free(ws);
                }
                wenv[wo++] = 0;
                i += seg + 1;
            }
            wenv[wo] = 0;  // double-NUL terminated
        }
        STARTUPINFOW si;
        PROCESS_INFORMATION pi;
        ZeroMemory(&si, sizeof(si));
        ZeroMemory(&pi, sizeof(pi));
        si.cb = sizeof(si);
        BOOL ok = CreateProcessW(NULL, wcmd, NULL, NULL, FALSE,
                                 wenv ? CREATE_UNICODE_ENVIRONMENT : 0,
                                 wenv, wdir, &si, &pi);
        free(wcmd);
        free(wdir);
        free(wenv);
        if (!ok) return 0;
        CloseHandle(pi.hThread);
        return (uint64_t)pi.hProcess;
    #else
        (void)blob_bytes;
        extern char** environ;
        // posix_spawn does no PATH lookup (unlike Windows CreateProcessA):
        // resolve a bare program name against $PATH so spawn("sh", ...) works.
        const char* prog = program_data;
        char prog_buf[4096];
        if (strchr(program_data, '/') == NULL) {
            const char* path_env = getenv("PATH");
            if (path_env) {
                const char* cur = path_env;
                while (*cur) {
                    const char* colon = strchr(cur, ':');
                    size_t dlen = colon ? (size_t)(colon - cur) : strlen(cur);
                    if (dlen > 0 && dlen + 1 + program_len + 1 <= sizeof(prog_buf)) {
                        memcpy(prog_buf, cur, dlen);
                        prog_buf[dlen] = '/';
                        memcpy(prog_buf + dlen + 1, program_data, program_len);
                        prog_buf[dlen + 1 + program_len] = 0;
                        if (access(prog_buf, X_OK) == 0) { prog = prog_buf; break; }
                    }
                    if (!colon) break;
                    cur = colon + 1;
                }
            }
        }
        char** argv = (char**)malloc((argc + 2) * sizeof(char*));
        if (!argv) return 0;
        argv[0] = (char*)prog;
        size_t ai = 1;
        for (size_t i = 0; i < args_blob_len; ) {
            size_t seg = 0;
            while (i + seg < args_blob_len && args_blob_data[i + seg] != 0) seg++;
            argv[ai++] = (char*)(args_blob_data + i);
            i += seg + 1;
        }
        argv[ai] = NULL;
        posix_spawn_file_actions_t fa;
        posix_spawn_file_actions_init(&fa);
        if (cwd_len > 0) {
            if (posix_spawn_file_actions_addchdir_np(&fa, cwd_data) != 0) {
                posix_spawn_file_actions_destroy(&fa);
                free(argv);
                return 0;
            }
        }
        char** envp = environ;
        char** env_parsed = NULL;
        if (env_blob_len > 0) {
            size_t envc = 0;
            for (size_t i = 0; i < env_blob_len; ) {
                size_t seg = 0;
                while (i + seg < env_blob_len && env_blob_data[i + seg] != 0) seg++;
                envc++;
                i += seg + 1;
            }
            env_parsed = (char**)malloc((envc + 1) * sizeof(char*));
            if (!env_parsed) { posix_spawn_file_actions_destroy(&fa); free(argv); return 0; }
            size_t ei = 0;
            for (size_t i = 0; i < env_blob_len; ) {
                size_t seg = 0;
                while (i + seg < env_blob_len && env_blob_data[i + seg] != 0) seg++;
                env_parsed[ei++] = (char*)(env_blob_data + i);
                i += seg + 1;
            }
            env_parsed[ei] = NULL;
            envp = env_parsed;
        }
        pid_t pid = 0;
        int r = posix_spawn(&pid, prog, &fa, NULL, argv, envp);
        posix_spawn_file_actions_destroy(&fa);
        free(env_parsed);
        free(argv);
        if (r != 0) return 0;
        return (uint64_t)pid;
    #endif

// @binding __os_process_pid
    #if defined(_WIN32) || defined(_WIN64)
        return (int64_t)GetProcessId((HANDLE)handle);
    #else
        return (int64_t)handle;
    #endif

// @binding __os_process_wait
    #if defined(_WIN32) || defined(_WIN64)
        if (WaitForSingleObject((HANDLE)handle, INFINITE) != WAIT_OBJECT_0) return -1;
        DWORD code = 0;
        if (!GetExitCodeProcess((HANDLE)handle, &code)) return -1;
        return (int32_t)code;
    #else
        int st = 0;
        if (waitpid((pid_t)handle, &st, 0) < 0) return -1;
        if (WIFEXITED(st)) return WEXITSTATUS(st);
        if (WIFSIGNALED(st)) return 128 + WTERMSIG(st);
        return -1;
    #endif

// @binding __os_process_close
    #if defined(_WIN32) || defined(_WIN64)
        return CloseHandle((HANDLE)handle) ? 0 : -1;
    #else
        (void)handle;
        return 0;
    #endif

// @binding __os_capture_spawn
    // MSVCRT quoting (same rules as __os_spawn; separate macro name so the
    // per-file single-emission of FROND_APPEND_ARG is not disturbed).
    #define FROND_APPEND_ARG_CAP(cmd, w, sd, sl) do { \
        int frond_q_ = 0; \
        for (size_t frond_k_ = 0; frond_k_ < (sl); frond_k_++) { \
            char frond_c_ = (sd)[frond_k_]; \
            if (frond_c_ == ' ' || frond_c_ == '\t' || frond_c_ == '"') { frond_q_ = 1; break; } \
        } \
        if ((w) > 0) (cmd)[(w)++] = ' '; \
        if (frond_q_) (cmd)[(w)++] = '"'; \
        size_t frond_bs_ = 0; \
        for (size_t frond_k_ = 0; frond_k_ < (sl); frond_k_++) { \
            char frond_c_ = (sd)[frond_k_]; \
            if (frond_c_ == '\\') { frond_bs_++; continue; } \
            if (frond_c_ == '"') { \
                for (size_t frond_b_ = 0; frond_b_ < frond_bs_ * 2; frond_b_++) (cmd)[(w)++] = '\\'; \
                (cmd)[(w)++] = '\\'; (cmd)[(w)++] = '"'; \
            } else { \
                for (size_t frond_b_ = 0; frond_b_ < frond_bs_; frond_b_++) (cmd)[(w)++] = '\\'; \
                (cmd)[(w)++] = frond_c_; \
            } \
            frond_bs_ = 0; \
        } \
        if (frond_q_) { \
            for (size_t frond_b_ = 0; frond_b_ < frond_bs_ * 2; frond_b_++) (cmd)[(w)++] = '\\'; \
            (cmd)[(w)++] = '"'; \
        } \
    } while (0)
    // Shared pre-scan: count NUL-separated segments + total bytes.
    size_t argc = 0;
    size_t blob_bytes = 0;
    for (size_t i = 0; i < args_blob_len; ) {
        size_t seg = 0;
        while (i + seg < args_blob_len && args_blob_data[i + seg] != 0) seg++;
        argc++;
        blob_bytes += seg;
        i += seg + 1;
    }
    #if defined(_WIN32) || defined(_WIN64)
        size_t cmd_cap = program_len * 2 + 3 + blob_bytes * 2 + argc * 4 + 1;
        char* cmd = (char*)malloc(cmd_cap);
        if (!cmd) return 0;
        size_t w = 0;
        FROND_APPEND_ARG_CAP(cmd, w, program_data, program_len);
        for (size_t i = 0; i < args_blob_len; ) {
            size_t seg = 0;
            while (i + seg < args_blob_len && args_blob_data[i + seg] != 0) seg++;
            if (seg > 0) FROND_APPEND_ARG_CAP(cmd, w, (const char*)(args_blob_data + i), seg);
            i += seg + 1;
        }
        cmd[w] = 0;
        // Wide bridge first: everything below the boundary is UTF-16.
        wchar_t* wcmd = frond_utf8_to_utf16(cmd, w);
        free(cmd);
        if (!wcmd) return 0;
        HANDLE rd = NULL, wr = NULL;
        SECURITY_ATTRIBUTES sa_pipe;
        ZeroMemory(&sa_pipe, sizeof(sa_pipe));
        sa_pipe.nLength = sizeof(sa_pipe);
        sa_pipe.bInheritHandle = TRUE;  // the write end must be inherited by the child
        if (!CreatePipe(&rd, &wr, &sa_pipe, 0)) { free(wcmd); return 0; }
        // The read end must not leak into the child (the child holds only the
        // write end, so the pipe reaches EOF when the child exits).
        SetHandleInformation(rd, HANDLE_FLAG_INHERIT, 0);
        // stdin = the NUL device (capture is non-interactive; Go's exec does
        // the same). Inheriting the caller's console handle fails when the
        // caller has no console (cmd exits 1 immediately).
        SECURITY_ATTRIBUTES sa_nul;
        ZeroMemory(&sa_nul, sizeof(sa_nul));
        sa_nul.nLength = sizeof(sa_nul);
        sa_nul.bInheritHandle = TRUE;
        HANDLE nul = CreateFileW(L"NUL", GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, &sa_nul, OPEN_EXISTING, 0, NULL);
        STARTUPINFOW si;
        PROCESS_INFORMATION pi;
        ZeroMemory(&si, sizeof(si));
        ZeroMemory(&pi, sizeof(pi));
        si.cb = sizeof(si);
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdInput = (nul != INVALID_HANDLE_VALUE) ? nul : NULL;
        si.hStdOutput = wr;
        si.hStdError = wr;
        // Optional working directory + full environment replacement (same
        // conventions as __os_spawn; UTF-8 blob -> UTF-16 block).
        wchar_t* wenv = NULL;
        if (env_blob_len > 0) {
            size_t segs = 1;
            for (size_t i = 0; i < env_blob_len; i++) if (env_blob_data[i] == 0) segs++;
            size_t wcap = env_blob_len + segs * 2 + 2;
            wenv = (wchar_t*)malloc(sizeof(wchar_t) * wcap);
            if (!wenv) { free(wcmd); CloseHandle(rd); CloseHandle(wr); return 0; }
            size_t wo = 0, i = 0;
            while (i < env_blob_len) {
                size_t seg = 0;
                while (i + seg < env_blob_len && env_blob_data[i + seg] != 0) seg++;
                if (seg > 0) {
                    wchar_t* ws = frond_utf8_to_utf16((const char*)(env_blob_data + i), seg);
                    if (!ws) { free(wcmd); free(wenv); CloseHandle(rd); CloseHandle(wr); return 0; }
                    for (size_t k = 0; ws[k]; k++) wenv[wo++] = ws[k];
                    free(ws);
                }
                wenv[wo++] = 0;
                i += seg + 1;
            }
            wenv[wo] = 0;
        }
        wchar_t* wdir = NULL;
        if (cwd_len > 0) {
            wdir = frond_utf8_to_utf16(cwd_data, cwd_len);
            if (!wdir) { free(wcmd); free(wenv); CloseHandle(rd); CloseHandle(wr); return 0; }
        }
        BOOL ok = CreateProcessW(NULL, wcmd, NULL, NULL, TRUE,
            wenv ? CREATE_UNICODE_ENVIRONMENT : 0,
            wenv, wdir, &si, &pi);
        free(wenv);
        free(wdir);
        free(wcmd);
        if (nul != INVALID_HANDLE_VALUE) CloseHandle(nul);
        if (!ok) { CloseHandle(rd); CloseHandle(wr); return 0; }
        CloseHandle(pi.hThread);
        CloseHandle(wr);  // parent must drop the write end, or EOF never arrives
        uint64_t* slots = (uint64_t*)malloc(2 * sizeof(uint64_t));
        if (!slots) { CloseHandle(pi.hProcess); CloseHandle(rd); return 0; }
        slots[0] = (uint64_t)pi.hProcess;
        slots[1] = (uint64_t)rd;
        return (uint64_t)(uintptr_t)slots;
    #else
        (void)blob_bytes;
        extern char** environ;
        char** argv = (char**)malloc((argc + 2) * sizeof(char*));
        if (!argv) return 0;
        // Same PATH resolution as __os_spawn (posix_spawn does no PATH lookup).
        const char* prog = program_data;
        char prog_buf[4096];
        if (strchr(program_data, '/') == NULL) {
            const char* path_env = getenv("PATH");
            if (path_env) {
                const char* cur = path_env;
                while (*cur) {
                    const char* colon = strchr(cur, ':');
                    size_t dlen = colon ? (size_t)(colon - cur) : strlen(cur);
                    if (dlen > 0 && dlen + 1 + program_len + 1 <= sizeof(prog_buf)) {
                        memcpy(prog_buf, cur, dlen);
                        prog_buf[dlen] = '/';
                        memcpy(prog_buf + dlen + 1, program_data, program_len);
                        prog_buf[dlen + 1 + program_len] = 0;
                        if (access(prog_buf, X_OK) == 0) { prog = prog_buf; break; }
                    }
                    if (!colon) break;
                    cur = colon + 1;
                }
            }
        }
        argv[0] = (char*)prog;
        size_t ai = 1;
        for (size_t i = 0; i < args_blob_len; ) {
            size_t seg = 0;
            while (i + seg < args_blob_len && args_blob_data[i + seg] != 0) seg++;
            argv[ai++] = (char*)(args_blob_data + i);
            i += seg + 1;
        }
        argv[ai] = NULL;
        int fds[2];
        if (pipe(fds) != 0) { free(argv); return 0; }
        posix_spawn_file_actions_t fa;
        posix_spawn_file_actions_init(&fa);
        if (cwd_len > 0) {
            if (posix_spawn_file_actions_addchdir_np(&fa, cwd_data) != 0) {
                posix_spawn_file_actions_destroy(&fa);
                free(argv);
                close(fds[0]); close(fds[1]);
                return 0;
            }
        }
        posix_spawn_file_actions_addopen(&fa, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
        posix_spawn_file_actions_adddup2(&fa, fds[1], STDOUT_FILENO);
        posix_spawn_file_actions_adddup2(&fa, fds[1], STDERR_FILENO);
        posix_spawn_file_actions_addclose(&fa, fds[0]);
        char** envp = environ;
        char** env_parsed = NULL;
        if (env_blob_len > 0) {
            size_t envc = 0;
            for (size_t i = 0; i < env_blob_len; ) {
                size_t seg = 0;
                while (i + seg < env_blob_len && env_blob_data[i + seg] != 0) seg++;
                envc++;
                i += seg + 1;
            }
            env_parsed = (char**)malloc((envc + 1) * sizeof(char*));
            if (!env_parsed) {
                posix_spawn_file_actions_destroy(&fa);
                free(argv);
                close(fds[0]); close(fds[1]);
                return 0;
            }
            size_t ei = 0;
            for (size_t i = 0; i < env_blob_len; ) {
                size_t seg = 0;
                while (i + seg < env_blob_len && env_blob_data[i + seg] != 0) seg++;
                env_parsed[ei++] = (char*)(env_blob_data + i);
                i += seg + 1;
            }
            env_parsed[ei] = NULL;
            envp = env_parsed;
        }
        pid_t pid = 0;
        int r = posix_spawn(&pid, prog, &fa, NULL, argv, envp);
        posix_spawn_file_actions_destroy(&fa);
        free(env_parsed);
        free(argv);
        if (r != 0) { close(fds[0]); close(fds[1]); return 0; }
        close(fds[1]);  // parent drops the write end so read() sees EOF
        int64_t* slots = (int64_t*)malloc(2 * sizeof(int64_t));
        if (!slots) { close(fds[0]); return 0; }
        slots[0] = (int64_t)pid;
        slots[1] = (int64_t)fds[0];
        return (uint64_t)(uintptr_t)slots;
    #endif

// @binding __os_capture_read_into
    #if defined(_WIN32) || defined(_WIN64)
        HANDLE rd = (HANDLE)((uint64_t*)(uintptr_t)handle)[1];
        DWORD n = 0;
        if (!ReadFile(rd, buf_data, (DWORD)buf_len, &n, NULL)) return -1;
        return (int64_t)n;
    #else
        int fd = (int)((int64_t*)(uintptr_t)handle)[1];
        ssize_t n = read(fd, buf_data, buf_len);
        return n <= 0 ? -1 : (int64_t)n;
    #endif

// @binding __os_capture_finish
    #if defined(_WIN32) || defined(_WIN64)
        uint64_t* slots = (uint64_t*)(uintptr_t)handle;
        int32_t code = -1;
        if (WaitForSingleObject((HANDLE)slots[0], INFINITE) == WAIT_OBJECT_0) {
            DWORD c = 0;
            if (GetExitCodeProcess((HANDLE)slots[0], &c)) code = (int32_t)c;
        }
        CloseHandle((HANDLE)slots[0]);
        CloseHandle((HANDLE)slots[1]);
        free(slots);
        return code;
    #else
        int64_t* slots = (int64_t*)(uintptr_t)handle;
        int st = 0;
        int32_t code = -1;
        if (waitpid((pid_t)slots[0], &st, 0) >= 0) {
            if (WIFEXITED(st)) code = WEXITSTATUS(st);
            else if (WIFSIGNALED(st)) code = 128 + WTERMSIG(st);
        }
        close((int)slots[1]);
        free(slots);
        return code;
    #endif

// @binding __os_executable_into
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t wpath[32768];  // Windows extended-length path bound
        DWORD n = GetModuleFileNameW(NULL, wpath, 32768);
        if (n == 0) return -1;
        int64_t bytes = frond_utf16_to_utf8_into(wpath, (char*)buf_data, buf_len);
        if (bytes == -1) return -2;
        if (bytes < 0) return -1;
        return bytes;
    #elif defined(__APPLE__)
        // Declared by hand: including <mach-o/dyld.h> inside a function body
        // pulls in headers with function definitions (OSByteOrder.h), which C
        // forbids. Prototype taken from dyld.h (returns 0 on success, -1 when
        // *bufsize is too small and receives the required size).
        extern int _NSGetExecutablePath(char* buf, uint32_t* bufsize);
        uint32_t size = (uint32_t)buf_len;
        if (_NSGetExecutablePath((char*)buf_data, &size) != 0) return -2;
        // The dyld path may contain symlinks (e.g. /tmp → /private/tmp); canonicalize.
        char resolved[4096];
        if (realpath((const char*)buf_data, resolved) != NULL && strlen(resolved) < buf_len) {
            memcpy(buf_data, resolved, strlen(resolved));
            return (int64_t)strlen(resolved);
        }
        return (int64_t)strlen((const char*)buf_data);
    #else
        ssize_t n = readlink("/proc/self/exe", (char*)buf_data, buf_len);
        if (n < 0) return -1;
        if ((size_t)n >= buf_len) return -2;
        return (int64_t)n;
    #endif

// @binding __os_process_wait_timeout
    #if defined(_WIN32) || defined(_WIN64)
        DWORD ms = (timeout_ms < 0) ? 0 : (DWORD)timeout_ms;
        DWORD w = WaitForSingleObject((HANDLE)handle, ms);
        if (w == WAIT_TIMEOUT) return -2;
        if (w != WAIT_OBJECT_0) return -1;
        DWORD code = 0;
        if (!GetExitCodeProcess((HANDLE)handle, &code)) return -1;
        return (int32_t)code;
    #else
        int64_t waited = 0;
        for (;;) {
            int st = 0;
            pid_t r = waitpid((pid_t)handle, &st, WNOHANG);
            if (r == (pid_t)handle) {
                if (WIFEXITED(st)) return WEXITSTATUS(st);
                if (WIFSIGNALED(st)) return 128 + WTERMSIG(st);
                return -1;
            }
            if (r < 0) return -1;
            if (waited >= timeout_ms) return -2;
            usleep(10000);  // 10ms poll step
            waited += 10;
        }
    #endif

// @binding __os_process_kill
    #if defined(_WIN32) || defined(_WIN64)
        return TerminateProcess((HANDLE)handle, 1) ? 0 : -1;
    #else
        return kill((pid_t)handle, SIGKILL) == 0 ? 0 : -1;
    #endif

// @binding __os_cpu_count
    #if defined(_WIN32) || defined(_WIN64)
        SYSTEM_INFO si;
        GetSystemInfo(&si);
        return (int64_t)si.dwNumberOfProcessors;
    #else
        long n = sysconf(_SC_NPROCESSORS_ONLN);
        return n < 0 ? 0 : (int64_t)n;
    #endif

// @binding __os_disk_space_into
    #if defined(_WIN32) || defined(_WIN64)
        // Wide bridge: the A variant decodes path bytes through the ANSI code
        // page, so non-ASCII paths never resolve.
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        ULARGE_INTEGER free_avail;
        ULARGE_INTEGER total;
        BOOL ok = GetDiskFreeSpaceExW(wpath, &free_avail, &total, NULL);
        free(wpath);
        if (!ok) return -1;
        memcpy(buf_data, &free_avail.QuadPart, 8);
        memcpy(buf_data + 8, &total.QuadPart, 8);
        return 0;
    #else
        struct statvfs vfs;
        if (statvfs(path_data, &vfs) < 0) return -1;
        uint64_t free_b = (uint64_t)vfs.f_bavail * (uint64_t)vfs.f_frsize;
        uint64_t total_b = (uint64_t)vfs.f_blocks * (uint64_t)vfs.f_frsize;
        memcpy(buf_data, &free_b, 8);
        memcpy(buf_data + 8, &total_b, 8);
        return 0;
    #endif

// @binding __os_usize_max
    return (size_t)UINTPTR_MAX;

// @binding __os_isize_max
    return (int64_t)INTPTR_MAX;

// @binding __os_isize_min
    return (int64_t)INTPTR_MIN;
