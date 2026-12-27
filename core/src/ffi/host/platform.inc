// Stable host ABI adapter: platform.inc
// Sections are concatenated from the former domain adapters.

// ===== legacy domain: io =====
// @include fcntl.h
// @include sys/stat.h
// @include unistd.h
// @include stdio.h
// @include string.h
// @include windows.h
// @include io.h
// @include direct.h
// @include limits.h
// @include stdlib.h
// @binding __file_open_raw
    #if defined(_WIN32) || defined(_WIN64)
        int posix_flags = 0;
        // Access mode must be decided MUTUALLY EXCLUSIVELY: OR-ing _O_WRONLY with
        // _O_RDWR (what the old bit-by-bit mapping produced for READ|WRITE) is an
        // invalid combination that makes MSVCRT abort the process.
        if ((flags & 3) == 3) {
            posix_flags |= _O_RDWR;
        } else if (flags & 2) {
            posix_flags |= _O_WRONLY;
        } else {
            posix_flags |= _O_RDONLY;
        }
        if (flags & 4) posix_flags |= _O_CREAT;
        if (flags & 8) posix_flags |= _O_TRUNC;
        if (flags & 16) posix_flags |= _O_APPEND;
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        int fd = _wopen(wpath, posix_flags | _O_BINARY, mode);
        free(wpath);
        return fd;
    #else
        int posix_flags = 0;
        if ((flags & 3) == 3) {
            posix_flags |= O_RDWR;
        } else if (flags & 2) {
            posix_flags |= O_WRONLY;
        } else {
            posix_flags |= O_RDONLY;
        }
        if (flags & 4) posix_flags |= O_CREAT;
        if (flags & 8) posix_flags |= O_TRUNC;
        if (flags & 16) posix_flags |= O_APPEND;
        return open(path_data, posix_flags, mode);
    #endif

// @binding __file_close_raw
    #if defined(_WIN32) || defined(_WIN64)
        return _close((int)fd);
    #else
        return close((int)fd);
    #endif

// @binding __file_read_into
    size_t count = len < buf_len ? len : buf_len;
    #if defined(_WIN32) || defined(_WIN64)
        if (count > INT_MAX) count = INT_MAX;
        return _read((int)fd, buf_data, (unsigned int)count);
    #else
        return read((int)fd, buf_data, count);
    #endif

// @binding __file_write
    size_t count = len < buf_len ? len : buf_len;
    #if defined(_WIN32) || defined(_WIN64)
        if (count > INT_MAX) count = INT_MAX;
        return _write((int)fd, buf_data, (unsigned int)count);
    #else
        return write((int)fd, buf_data, count);
    #endif

// @binding __file_seek_raw
    #if defined(_WIN32) || defined(_WIN64)
        int origin = whence == 0 ? FILE_BEGIN : (whence == 1 ? FILE_CURRENT : FILE_END);
        LONG high = (LONG)(offset >> 32);
        DWORD low = SetFilePointer((HANDLE)(intptr_t)fd, (LONG)(offset & 0xFFFFFFFF), &high, origin);
        if (low == INVALID_SET_FILE_POINTER) return -1;
        return ((int64_t)high << 32) | (int64_t)low;
    #else
        int posix_whence = whence == 0 ? SEEK_SET : (whence == 1 ? SEEK_CUR : SEEK_END);
        return lseek((int)fd, offset, posix_whence);
    #endif

// @binding __file_remove_raw
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        int rc = _wunlink(wpath);
        free(wpath);
        return rc;
    #else
        return unlink(path_data);
    #endif

// @binding __file_rename_raw
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wold = frond_utf8_to_utf16(old_data, old_len);
        wchar_t* wnew = frond_utf8_to_utf16(new_data, new_len);
        if (!wold || !wnew) { free(wold); free(wnew); return -1; }
        int rc = _wrename(wold, wnew);
        free(wold); free(wnew);
        return rc;
    #else
        return rename(old_data, new_data);
    #endif

// @binding __stdout_write_raw
    #if defined(_WIN32) || defined(_WIN64)
        HANDLE h = GetStdHandle(STD_OUTPUT_HANDLE);
        DWORD mode;
        // Real console (GetConsoleMode test, same as __os_is_tty): raw UTF-8
        // bytes would be rendered through the active ANSI code page (GBK
        // etc.) — write UTF-16 via WriteConsoleW instead. Pipes/files/redirects
        // keep raw UTF-8 bytes (correct for data sinks).
        if (h != INVALID_HANDLE_VALUE && GetConsoleMode(h, &mode)) {
            wchar_t* w = frond_utf8_to_utf16(s_data, s_len);
            if (!w) return -1;
            DWORD written;
            BOOL ok = WriteConsoleW(h, w, (DWORD)wcslen(w), &written, NULL);
            free(w);
            return ok ? 0 : -1;
        }
        DWORD written;
        if (!WriteFile(h, s_data, (DWORD)s_len, &written, NULL)) return -1;
        return 0;
    #else
        ssize_t n = write(STDOUT_FILENO, s_data, s_len);
        return n < 0 ? -1 : 0;
    #endif

// @binding __stderr_write_raw
    #if defined(_WIN32) || defined(_WIN64)
        HANDLE h = GetStdHandle(STD_ERROR_HANDLE);
        DWORD mode;
        if (h != INVALID_HANDLE_VALUE && GetConsoleMode(h, &mode)) {
            wchar_t* w = frond_utf8_to_utf16(s_data, s_len);
            if (!w) return -1;
            DWORD written;
            BOOL ok = WriteConsoleW(h, w, (DWORD)wcslen(w), &written, NULL);
            free(w);
            return ok ? 0 : -1;
        }
        DWORD written;
        if (!WriteFile(h, s_data, (DWORD)s_len, &written, NULL)) return -1;
        return 0;
    #else
        ssize_t n = write(STDERR_FILENO, s_data, s_len);
        return n < 0 ? -1 : 0;
    #endif

// @binding __stdin_readln_into
    size_t total = 0;
    char ch;
    #if defined(_WIN32) || defined(_WIN64)
        // Real console: byte reads come back in the OEM code page — non-ASCII
        // input would be mojibake. ReadConsoleW gives UTF-16 (line editing and
        // echo handled by the console), bridged to UTF-8 here. Cap the wchar
        // count so the worst-case UTF-8 (3 bytes/char) fits buf (the tail of
        // an over-long line is delivered by the next call, like the byte loop).
        HANDLE h = GetStdHandle(STD_INPUT_HANDLE);
        DWORD mode;
        if (h != INVALID_HANDLE_VALUE && GetConsoleMode(h, &mode)) {
            DWORD cap = (DWORD)(buf_len / 3);
            wchar_t wline[4096];
            if (cap == 0) return -1;
            if (cap > 4096) cap = 4096;
            DWORD nchars = 0;
            if (!ReadConsoleW(h, wline, cap, &nchars, NULL)) return -1;
            if (nchars == 0) return 1;  // EOF (Ctrl+Z)
            while (nchars > 0 && (wline[nchars-1] == L'\n' || wline[nchars-1] == L'\r')) nchars--;
            wline[nchars] = 0;
            int64_t bytes = frond_utf16_to_utf8_into(wline, (char*)buf_data, buf_len);
            if (bytes < 0) return -1;
            return bytes;
        }
        int n;
        while (total < buf_len) {
            n = _read(0, &ch, 1);
            if (n < 0) return -1;
            if (n == 0) return total == 0 ? 1 : (int64_t)total;
            if (ch == '\n') return (int64_t)total;
            buf_data[total++] = ch;
        }
    #else
        ssize_t n;
        while (total < buf_len) {
            n = read(STDIN_FILENO, &ch, 1);
            if (n < 0) return -1;
            if (n == 0) return total == 0 ? 1 : (int64_t)total;
            if (ch == '\n') return (int64_t)total;
            buf_data[total++] = ch;
        }
    #endif
    return (int64_t)total;

// @binding __dir_create_raw
    #if defined(_WIN32) || defined(_WIN64)
        // Walk in UTF-8 (separators are ASCII, never part of a multi-byte
        // UTF-8 sequence, so truncation stays on character boundaries), then
        // bridge each level to _wmkdir.
        if (recursive) {
            char buf[4096];
            size_t len = path_len < sizeof(buf)-1 ? path_len : sizeof(buf)-1;
            memcpy(buf, path_data, len);
            buf[len] = 0;
            for (char* p = buf+1; *p; p++) {
                if (*p == '/' || *p == '\\') {
                    *p = 0;
                    wchar_t* wseg = frond_utf8_to_utf16(buf, strlen(buf));
                    if (wseg) { _wmkdir(wseg); free(wseg); }
                    *p = '/';
                }
            }
            wchar_t* wfull = frond_utf8_to_utf16(buf, strlen(buf));
            if (!wfull) return -1;
            int rc = _wmkdir(wfull);
            free(wfull);
            return rc;
        }
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        int rc = _wmkdir(wpath);
        free(wpath);
        return rc;
    #else
        if (recursive) {
            char buf[4096];
            size_t len = path_len < sizeof(buf)-1 ? path_len : sizeof(buf)-1;
            memcpy(buf, path_data, len);
            buf[len] = 0;
            for (char* p = buf+1; *p; p++) {
                if (*p == '/') { *p = 0; mkdir(buf, 0755); *p = '/'; }
            }
            return mkdir(buf, 0755);
        }
        return mkdir(path_data, 0755);
    #endif

// @binding __dir_remove_raw
    (void)recursive;
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        int rc = _wrmdir(wpath);
        free(wpath);
        return rc;
    #else
        return rmdir(path_data);
    #endif

// @binding __file_chmod_raw
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        int rc = _wchmod(wpath, mode);
        free(wpath);
        return rc;
    #else
        return chmod(path_data, mode);
    #endif

// @binding __file_stat_into
    #if defined(_WIN32) || defined(_WIN64)
        struct _stat64 st;
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        int src = _wstat64(wpath, &st);
        free(wpath);
        if (src < 0) return -1;
        uint64_t size = (uint64_t)st.st_size;
        int64_t mtime = (int64_t)st.st_mtime * 1000000000LL;
        int64_t ctime = (int64_t)st.st_ctime * 1000000000LL;
        int32_t kind = (st.st_mode & _S_IFREG) ? 0 : (st.st_mode & _S_IFDIR) ? 1 : 3;
        memcpy(buf_data, &size, 8);
        memcpy(buf_data + 8, &mtime, 8);
        memcpy(buf_data + 16, &ctime, 8);
        memcpy(buf_data + 24, &kind, 4);
        return 0;
    #elif defined(__APPLE__)
        struct stat st;
        if (stat(path_data, &st) < 0) return -1;
        uint64_t size = (uint64_t)st.st_size;
        int64_t mtime = (int64_t)st.st_mtimespec.tv_sec * 1000000000LL + st.st_mtimespec.tv_nsec;
        int64_t ctime = (int64_t)st.st_ctimespec.tv_sec * 1000000000LL + st.st_ctimespec.tv_nsec;
        int32_t kind = S_ISREG(st.st_mode) ? 0 : S_ISDIR(st.st_mode) ? 1 : S_ISLNK(st.st_mode) ? 2 : 3;
        memcpy(buf_data, &size, 8);
        memcpy(buf_data + 8, &mtime, 8);
        memcpy(buf_data + 16, &ctime, 8);
        memcpy(buf_data + 24, &kind, 4);
        return 0;
    #else
        struct stat st;
        if (stat(path_data, &st) < 0) return -1;
        uint64_t size = (uint64_t)st.st_size;
        int64_t mtime = (int64_t)st.st_mtim.tv_sec * 1000000000LL + st.st_mtim.tv_nsec;
        int64_t ctime = (int64_t)st.st_ctim.tv_sec * 1000000000LL + st.st_ctim.tv_nsec;
        int32_t kind = S_ISREG(st.st_mode) ? 0 : S_ISDIR(st.st_mode) ? 1 : S_ISLNK(st.st_mode) ? 2 : 3;
        memcpy(buf_data, &size, 8);
        memcpy(buf_data + 8, &mtime, 8);
        memcpy(buf_data + 16, &ctime, 8);
        memcpy(buf_data + 24, &kind, 4);
        return 0;
    #endif

// @binding __file_fstat_into
    #if defined(_WIN32) || defined(_WIN64)
        struct _stat64 st;
        if (_fstat64((int)fd, &st) < 0) return -1;
        uint64_t size = (uint64_t)st.st_size;
        int64_t mtime = (int64_t)st.st_mtime * 1000000000LL;
        int64_t ctime = (int64_t)st.st_ctime * 1000000000LL;
        int32_t kind = (st.st_mode & _S_IFREG) ? 0 : (st.st_mode & _S_IFDIR) ? 1 : 3;
        memcpy(buf_data, &size, 8);
        memcpy(buf_data + 8, &mtime, 8);
        memcpy(buf_data + 16, &ctime, 8);
        memcpy(buf_data + 24, &kind, 4);
        return 0;
    #elif defined(__APPLE__)
        struct stat st;
        if (fstat((int)fd, &st) < 0) return -1;
        uint64_t size = (uint64_t)st.st_size;
        int64_t mtime = (int64_t)st.st_mtimespec.tv_sec * 1000000000LL + st.st_mtimespec.tv_nsec;
        int64_t ctime = (int64_t)st.st_ctimespec.tv_sec * 1000000000LL + st.st_ctimespec.tv_nsec;
        int32_t kind = S_ISREG(st.st_mode) ? 0 : S_ISDIR(st.st_mode) ? 1 : S_ISLNK(st.st_mode) ? 2 : 3;
        memcpy(buf_data, &size, 8);
        memcpy(buf_data + 8, &mtime, 8);
        memcpy(buf_data + 16, &ctime, 8);
        memcpy(buf_data + 24, &kind, 4);
        return 0;
    #else
        struct stat st;
        if (fstat((int)fd, &st) < 0) return -1;
        uint64_t size = (uint64_t)st.st_size;
        int64_t mtime = (int64_t)st.st_mtim.tv_sec * 1000000000LL + st.st_mtim.tv_nsec;
        int64_t ctime = (int64_t)st.st_ctim.tv_sec * 1000000000LL + st.st_ctim.tv_nsec;
        int32_t kind = S_ISREG(st.st_mode) ? 0 : S_ISDIR(st.st_mode) ? 1 : S_ISLNK(st.st_mode) ? 2 : 3;
        memcpy(buf_data, &size, 8);
        memcpy(buf_data + 8, &mtime, 8);
        memcpy(buf_data + 16, &ctime, 8);
        memcpy(buf_data + 24, &kind, 4);
        return 0;
    #endif

// @binding __dir_list_into
    #if defined(_WIN32) || defined(_WIN64)
        WIN32_FIND_DATAW fd;
        wchar_t pattern[4096];
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        size_t wl = wcslen(wpath);
        if (wl >= sizeof(pattern) / sizeof(pattern[0]) - 3) { free(wpath); return -2; }
        memcpy(pattern, wpath, sizeof(wchar_t) * wl);
        free(wpath);
        pattern[wl] = L'\\';
        pattern[wl + 1] = L'*';
        pattern[wl + 2] = 0;
        HANDLE h = FindFirstFileW(pattern, &fd);
        if (h == INVALID_HANDLE_VALUE) return -1;
        size_t count = 0;
        size_t names_pos = 0;
        do {
            if (wcscmp(fd.cFileName, L".") == 0 || wcscmp(fd.cFileName, L"..") == 0) continue;
            if (count >= max_count) { FindClose(h); return -3; }
            int64_t nlen = frond_utf16_to_utf8_into(fd.cFileName,
                (char*)(names_buf_data + names_pos), names_buf_len - names_pos);
            if (nlen == -1) { FindClose(h); return -2; }  // names buffer too small
            if (nlen < 0) { FindClose(h); return -2; }    // conversion failure
            if ((count + 1) * 4 > name_offsets_len) { FindClose(h); return -2; }
            if (count >= kinds_buf_len) { FindClose(h); return -2; }
            uint32_t off = (uint32_t)names_pos;
            memcpy(name_offsets_data + count * 4, &off, 4);
            uint8_t kind = 0;
            DWORD attr = fd.dwFileAttributes;
            if (attr & FILE_ATTRIBUTE_DIRECTORY) kind = 1;
            else if (attr & FILE_ATTRIBUTE_REPARSE_POINT) kind = 2;
            else kind = 0;
            kinds_buf_data[count] = kind;
            names_pos += (size_t)nlen;
            count++;
        } while (FindNextFileW(h, &fd));
        FindClose(h);
        return (int64_t)count;
    #else
        #if defined(__APPLE__) || defined(__linux__) || defined(__unix__)
            #include <dirent.h>
        #endif
        DIR* d = opendir(path_data);
        if (!d) return -1;
        size_t count = 0;
        size_t names_pos = 0;
        struct dirent* e;
        while ((e = readdir(d)) != NULL) {
            if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
            if (count >= max_count) { closedir(d); return -3; }
            size_t nlen = strlen(e->d_name);
            if (names_pos + nlen > names_buf_len) { closedir(d); return -2; }
            if ((count + 1) * 4 > name_offsets_len) { closedir(d); return -2; }
            if (count >= kinds_buf_len) { closedir(d); return -2; }
            memcpy(names_buf_data + names_pos, e->d_name, nlen);
            uint32_t off = (uint32_t)names_pos;
            memcpy(name_offsets_data + count * 4, &off, 4);
            uint8_t kind = 3;
            switch (e->d_type) {
                case DT_REG: kind = 0; break;
                case DT_DIR: kind = 1; break;
                case DT_LNK: kind = 2; break;
                default: kind = 3; break;
            }
            kinds_buf_data[count] = kind;
            names_pos += nlen;
            count++;
        }
        closedir(d);
        return (int64_t)count;
    #endif

// @binding __file_exists_raw
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return 0;
        DWORD attr = GetFileAttributesW(wpath);
        free(wpath);
        return attr != INVALID_FILE_ATTRIBUTES ? 1 : 0;
    #else
        return access(path_data, F_OK) == 0 ? 1 : 0;
    #endif

// @binding __file_copy_raw
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wsrc = frond_utf8_to_utf16(src_data, src_len);
        wchar_t* wdst = frond_utf8_to_utf16(dst_data, dst_len);
        if (!wsrc || !wdst) { free(wsrc); free(wdst); return -1; }
        BOOL ok = CopyFileW(wsrc, wdst, FALSE);
        free(wsrc); free(wdst);
        return ok ? 0 : -1;
    #else
        int in = open(src_data, O_RDONLY);
        if (in < 0) return -1;
        int out = open(dst_data, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (out < 0) { close(in); return -1; }
        char buf[65536];
        for (;;) {
            ssize_t n = read(in, buf, sizeof(buf));
            if (n < 0) { close(in); close(out); return -1; }
            if (n == 0) break;
            ssize_t w = write(out, buf, (size_t)n);
            if (w != n) { close(in); close(out); return -1; }
        }
        close(in);
        close(out);
        return 0;
    #endif

// @binding __fs_realpath_into
    #if defined(_WIN32) || defined(_WIN64)
        wchar_t* wpath = frond_utf8_to_utf16(path_data, path_len);
        if (!wpath) return -1;
        wchar_t* r = _wfullpath(NULL, wpath, 0);
        free(wpath);
        if (!r) return -1;
        if (GetFileAttributesW(r) == INVALID_FILE_ATTRIBUTES) { free(r); return -1; }
        int64_t n = frond_utf16_to_utf8_into(r, (char*)buf_data, buf_len);
        free(r);
        if (n == -1) return -2;
        if (n < 0) return -1;
        return n;
    #else
        if ((size_t)buf_len < PATH_MAX) return -2;
        if (!realpath(path_data, (char*)buf_data)) return -1;
        size_t n = strlen((char*)buf_data);
        return (int64_t)n;
    #endif

// ===== legacy domain: net =====
// @include sys/socket.h
// @include sys/types.h
// @include netinet/in.h
// @include arpa/inet.h
// @include netdb.h
// @include winsock2.h
// @include ws2tcpip.h
// @include string.h
// @include unistd.h
// @include errno.h
// @include frond_socket.h
// @binding __net_tcp_connect_v4
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
        SOCKET s = socket(AF_INET, SOCK_STREAM, 0);
        if (s == INVALID_SOCKET || !frond_net_set_nonblocking(s, 1)) {
            if (s != INVALID_SOCKET) closesocket(s);
            return -1;
        }
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        if (connect(s, (struct sockaddr*)&addr, sizeof(addr)) == SOCKET_ERROR) {
            if (!frond_net_connect_pending()) { closesocket(s); return -1; }
        }
        return (int64_t)s;
    #else
        int fd = socket(AF_INET, SOCK_STREAM, 0);
        if (fd < 0 || !frond_net_set_nonblocking(fd, 1)) {
            if (fd >= 0) close(fd);
            return -1;
        }
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        if (connect(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
            if (!frond_net_connect_pending()) { close(fd); return -1; }
        }
        return (int64_t)fd;
    #endif

// @binding __net_tcp_connect_status
    #if defined(_WIN32) || defined(_WIN64)
        return frond_net_connect_status((SOCKET)fd);
    #else
        return frond_net_connect_status((int)fd);
    #endif

// @binding __net_tcp_listen_v4
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
        SOCKET s = socket(AF_INET, SOCK_STREAM, 0);
        if (s == INVALID_SOCKET || !frond_net_set_nonblocking(s, 1)) {
            if (s != INVALID_SOCKET) closesocket(s);
            return -1;
        }
        if (reuse_addr) {
            BOOL opt = TRUE;
            setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
        }
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        if (bind(s, (struct sockaddr*)&addr, sizeof(addr)) == SOCKET_ERROR) {
            closesocket(s);
            return -1;
        }
        if (listen(s, 128) == SOCKET_ERROR) {
            closesocket(s);
            return -1;
        }
        return (int64_t)s;
    #else
        int fd = socket(AF_INET, SOCK_STREAM, 0);
        if (fd < 0 || !frond_net_set_nonblocking(fd, 1)) {
            if (fd >= 0) close(fd);
            return -1;
        }
        if (reuse_addr) {
            int opt = 1;
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
        }
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        if (bind(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
            close(fd);
            return -1;
        }
        if (listen(fd, 128) < 0) {
            close(fd);
            return -1;
        }
        return (int64_t)fd;
    #endif

// @binding __net_tcp_accept
    if (peer_addr_len < 19) return -1;
    struct sockaddr_storage addr;
    #if defined(_WIN32)
        int size = sizeof(addr);
        int64_t result = (int64_t)accept((SOCKET)fd, (struct sockaddr*)&addr, &size);
    #else
        socklen_t size = sizeof(addr);
        int64_t result = accept((int)fd, (struct sockaddr*)&addr, &size);
    #endif
    if (result == -1) return frond_net_would_block() ? -3 : -1;
    if (!frond_net_set_nonblocking(
        #if defined(_WIN32)
            (SOCKET)result,
        #else
            (int)result,
        #endif
            1)) {
        #if defined(_WIN32)
            closesocket((SOCKET)result);
        #else
            close((int)result);
        #endif
        return -1;
    }
    if (addr.ss_family == AF_INET) {
        const struct sockaddr_in *a = (const struct sockaddr_in *)&addr;
        memcpy(peer_addr_data, &a->sin_addr, 4);
        peer_addr_data[16] = 4;
        memcpy(peer_addr_data + 17, &a->sin_port, 2);
    } else if (addr.ss_family == AF_INET6) {
        const struct sockaddr_in6 *a = (const struct sockaddr_in6 *)&addr;
        memcpy(peer_addr_data, &a->sin6_addr, 16);
        peer_addr_data[16] = 6;
        memcpy(peer_addr_data + 17, &a->sin6_port, 2);
    } else {
        #if defined(_WIN32)
            closesocket((SOCKET)result);
        #else
            close((int)result);
        #endif
        return -1;
    }
    return result;

// @binding __net_local_addr
    if (endpoint_len < 19) return -1;
    struct sockaddr_storage addr;
    #if defined(_WIN32)
        int size = sizeof(addr);
        int result = getsockname((SOCKET)fd, (struct sockaddr*)&addr, &size);
    #else
        socklen_t size = sizeof(addr);
        int result = getsockname((int)fd, (struct sockaddr*)&addr, &size);
    #endif
    if (result != 0) return -1;
    if (addr.ss_family == AF_INET) {
        const struct sockaddr_in *a = (const struct sockaddr_in *)&addr;
        memcpy(endpoint_data, &a->sin_addr, 4);
        endpoint_data[16] = 4;
        memcpy(endpoint_data + 17, &a->sin_port, 2);
    } else if (addr.ss_family == AF_INET6) {
        const struct sockaddr_in6 *a = (const struct sockaddr_in6 *)&addr;
        memcpy(endpoint_data, &a->sin6_addr, 16);
        endpoint_data[16] = 6;
        memcpy(endpoint_data + 17, &a->sin6_port, 2);
    } else {
        return -1;
    }
    return result;

// @binding __net_tcp_read
    if (len > buf_len || len > 2147483647) return -1;
    #if defined(_WIN32) || defined(_WIN64)
        int n = recv((SOCKET)fd, (char*)buf_data, (int)len, 0);
        if (n == SOCKET_ERROR) return frond_net_would_block() ? -3 : -1;
        return (int64_t)n;
    #else
        ssize_t n = recv((int)fd, buf_data, (size_t)len, 0);
        if (n < 0 && frond_net_would_block()) return -3;
        return (int64_t)n;
    #endif

// @binding __net_tcp_write
    if (len > buf_len || len > 2147483647) return -1;
    #if defined(_WIN32) || defined(_WIN64)
        int n = send((SOCKET)fd, (const char*)buf_data, (int)len, 0);
        if (n == SOCKET_ERROR) return frond_net_would_block() ? -3 : -1;
        return (int64_t)n;
    #else
        ssize_t n = send((int)fd, buf_data, (size_t)len, frond_net_send_flags());
        if (n < 0 && frond_net_would_block()) return -3;
        return (int64_t)n;
    #endif

// @binding __net_tcp_close_raw
    #if defined(_WIN32) || defined(_WIN64)
        return closesocket((SOCKET)fd) == 0 ? 0 : -1;
    #else
        return close((int)fd);
    #endif

// @binding __net_udp_bind_v4
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
        SOCKET s = socket(AF_INET, SOCK_DGRAM, 0);
        if (s == INVALID_SOCKET || !frond_net_set_nonblocking(s, 1)) {
            if (s != INVALID_SOCKET) closesocket(s);
            return -1;
        }
        if (reuse_addr) {
            BOOL opt = TRUE;
            setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
        }
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        if (bind(s, (struct sockaddr*)&addr, sizeof(addr)) == SOCKET_ERROR) {
            closesocket(s);
            return -1;
        }
        return (int64_t)s;
    #else
        int fd = socket(AF_INET, SOCK_DGRAM, 0);
        if (fd < 0 || !frond_net_set_nonblocking(fd, 1)) {
            if (fd >= 0) close(fd);
            return -1;
        }
        if (reuse_addr) {
            int opt = 1;
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
        }
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        if (bind(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
            close(fd);
            return -1;
        }
        return (int64_t)fd;
    #endif

// @binding __net_udp_send_to_v4
    #if defined(_WIN32) || defined(_WIN64)
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        int n = sendto((SOCKET)fd, (const char*)buf_data, (int)buf_len, 0, (struct sockaddr*)&addr, sizeof(addr));
        if (n == SOCKET_ERROR) return frond_net_would_block() ? -3 : -1;
        return n < 0 && frond_net_would_block() ? -3 : (int64_t)n;
    #else
        struct sockaddr_in addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin_family = AF_INET;
        addr.sin_port = htons(port);
        addr.sin_addr.s_addr = htonl(ip_bits);
        ssize_t n = sendto((int)fd, buf_data, buf_len, 0, (struct sockaddr*)&addr, sizeof(addr));
        return n < 0 && frond_net_would_block() ? -3 : (int64_t)n;
    #endif

// @binding __net_udp_recv_from
    if (src_addr_len < 19) return -1;
    struct sockaddr_storage addr;
    #if defined(_WIN32)
        int size = sizeof(addr);
        if (buf_len > 2147483647) return -1;
        int result = recvfrom((SOCKET)fd, (char*)buf_data, (int)buf_len, 0, (struct sockaddr*)&addr, &size);
        if (result == SOCKET_ERROR) {
            int error = WSAGetLastError();
            if (frond_net_would_block()) return -3;
        }
    #else
        socklen_t size = sizeof(addr);
        ssize_t result = recvfrom((int)fd, buf_data, buf_len, 0, (struct sockaddr*)&addr, &size);
        if (result < 0 && frond_net_would_block()) return -3;
    #endif
    if (result < 0) return -1;
    if (addr.ss_family == AF_INET) {
        const struct sockaddr_in *a = (const struct sockaddr_in *)&addr;
        memcpy(src_addr_data, &a->sin_addr, 4);
        src_addr_data[16] = 4;
        memcpy(src_addr_data + 17, &a->sin_port, 2);
    } else if (addr.ss_family == AF_INET6) {
        const struct sockaddr_in6 *a = (const struct sockaddr_in6 *)&addr;
        memcpy(src_addr_data, &a->sin6_addr, 16);
        src_addr_data[16] = 6;
        memcpy(src_addr_data + 17, &a->sin6_port, 2);
    } else {
        return -1;
    }
    return result;

// @binding __net_resolve_into
    if (!host_len || memchr(host_data, 0, host_len)) return -1;
    if (max_count > out_buf_len / 17) return -2;
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
    #endif
    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    struct addrinfo* res;
    int err = getaddrinfo(host_data, NULL, &hints, &res);
    if (err != 0) return -1;
    size_t count = 0;
    for (struct addrinfo* p = res; p != NULL; p = p->ai_next) {
        if (count >= max_count) break;
        if (count * 17 + 17 > out_buf_len) { freeaddrinfo(res); return -2; }
        if (p->ai_family == AF_INET) {
            struct sockaddr_in* sa = (struct sockaddr_in*)p->ai_addr;
            uint32_t addr = sa->sin_addr.s_addr;
            memcpy(out_buf_data + count * 17, &addr, 4);
            out_buf_data[count * 17 + 16] = 4;
            count++;
        } else if (p->ai_family == AF_INET6) {
            struct sockaddr_in6* sa = (struct sockaddr_in6*)p->ai_addr;
            memcpy(out_buf_data + count * 17, &sa->sin6_addr.s6_addr, 16);
            out_buf_data[count * 17 + 16] = 6;
            count++;
        }
    }
    freeaddrinfo(res);
    return (int64_t)count;

// @binding __net_tcp_connect_v6
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
        SOCKET s = socket(AF_INET6, SOCK_STREAM, 0);
        if (s == INVALID_SOCKET || !frond_net_set_nonblocking(s, 1)) {
            if (s != INVALID_SOCKET) closesocket(s);
            return -1;
        }
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        if (connect(s, (struct sockaddr*)&addr, sizeof(addr)) == SOCKET_ERROR) {
            if (!frond_net_connect_pending()) { closesocket(s); return -1; }
        }
        return (int64_t)s;
    #else
        int fd = socket(AF_INET6, SOCK_STREAM, 0);
        if (fd < 0 || !frond_net_set_nonblocking(fd, 1)) {
            if (fd >= 0) close(fd);
            return -1;
        }
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        if (connect(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
            if (!frond_net_connect_pending()) { close(fd); return -1; }
        }
        return (int64_t)fd;
    #endif

// @binding __net_tcp_listen_v6
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
        SOCKET s = socket(AF_INET6, SOCK_STREAM, 0);
        if (s == INVALID_SOCKET || !frond_net_set_nonblocking(s, 1)) {
            if (s != INVALID_SOCKET) closesocket(s);
            return -1;
        }
        if (reuse_addr) {
            BOOL opt = TRUE;
            setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
        }
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        if (bind(s, (struct sockaddr*)&addr, sizeof(addr)) == SOCKET_ERROR) {
            closesocket(s);
            return -1;
        }
        if (listen(s, 128) == SOCKET_ERROR) {
            closesocket(s);
            return -1;
        }
        return (int64_t)s;
    #else
        int fd = socket(AF_INET6, SOCK_STREAM, 0);
        if (fd < 0 || !frond_net_set_nonblocking(fd, 1)) {
            if (fd >= 0) close(fd);
            return -1;
        }
        if (reuse_addr) {
            int opt = 1;
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
        }
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        if (bind(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
            close(fd);
            return -1;
        }
        if (listen(fd, 128) < 0) {
            close(fd);
            return -1;
        }
        return (int64_t)fd;
    #endif

// @binding __net_udp_bind_v6
    #if defined(_WIN32) || defined(_WIN64)
        { static LONG _wsa_rc = 0; if (InterlockedExchangeAdd(&_wsa_rc, 1) == 0) { WSADATA _d; if (WSAStartup(MAKEWORD(2,2), &_d) != 0) { InterlockedDecrement(&_wsa_rc); return -1; } } }
        SOCKET s = socket(AF_INET6, SOCK_DGRAM, 0);
        if (s == INVALID_SOCKET || !frond_net_set_nonblocking(s, 1)) {
            if (s != INVALID_SOCKET) closesocket(s);
            return -1;
        }
        if (reuse_addr) {
            BOOL opt = TRUE;
            setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
        }
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        if (bind(s, (struct sockaddr*)&addr, sizeof(addr)) == SOCKET_ERROR) {
            closesocket(s);
            return -1;
        }
        return (int64_t)s;
    #else
        int fd = socket(AF_INET6, SOCK_DGRAM, 0);
        if (fd < 0 || !frond_net_set_nonblocking(fd, 1)) {
            if (fd >= 0) close(fd);
            return -1;
        }
        if (reuse_addr) {
            int opt = 1;
            setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
        }
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        if (bind(fd, (struct sockaddr*)&addr, sizeof(addr)) < 0) {
            close(fd);
            return -1;
        }
        return (int64_t)fd;
    #endif

// @binding __net_udp_send_to_v6
    #if defined(_WIN32) || defined(_WIN64)
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        int n = sendto((SOCKET)fd, (const char*)buf_data, (int)buf_len, 0, (struct sockaddr*)&addr, sizeof(addr));
        if (n == SOCKET_ERROR) return frond_net_would_block() ? -3 : -1;
        return n < 0 && frond_net_would_block() ? -3 : (int64_t)n;
    #else
        struct sockaddr_in6 addr;
        memset(&addr, 0, sizeof(addr));
        addr.sin6_family = AF_INET6;
        addr.sin6_port = htons(port);
        addr.sin6_addr.s6_addr[0] = (uint8_t)(ip_hi >> 56);
        addr.sin6_addr.s6_addr[1] = (uint8_t)(ip_hi >> 48);
        addr.sin6_addr.s6_addr[2] = (uint8_t)(ip_hi >> 40);
        addr.sin6_addr.s6_addr[3] = (uint8_t)(ip_hi >> 32);
        addr.sin6_addr.s6_addr[4] = (uint8_t)(ip_hi >> 24);
        addr.sin6_addr.s6_addr[5] = (uint8_t)(ip_hi >> 16);
        addr.sin6_addr.s6_addr[6] = (uint8_t)(ip_hi >> 8);
        addr.sin6_addr.s6_addr[7] = (uint8_t)(ip_hi);
        addr.sin6_addr.s6_addr[8] = (uint8_t)(ip_lo >> 56);
        addr.sin6_addr.s6_addr[9] = (uint8_t)(ip_lo >> 48);
        addr.sin6_addr.s6_addr[10] = (uint8_t)(ip_lo >> 40);
        addr.sin6_addr.s6_addr[11] = (uint8_t)(ip_lo >> 32);
        addr.sin6_addr.s6_addr[12] = (uint8_t)(ip_lo >> 24);
        addr.sin6_addr.s6_addr[13] = (uint8_t)(ip_lo >> 16);
        addr.sin6_addr.s6_addr[14] = (uint8_t)(ip_lo >> 8);
        addr.sin6_addr.s6_addr[15] = (uint8_t)(ip_lo);
        ssize_t n = sendto((int)fd, buf_data, buf_len, 0, (struct sockaddr*)&addr, sizeof(addr));
        return n < 0 && frond_net_would_block() ? -3 : (int64_t)n;
    #endif

// ===== legacy domain: time =====
// @include time.h
// @include windows.h
// @include stdlib.h
// @binding __instant_now_ns
    #if defined(_WIN32) || defined(_WIN64)
        LARGE_INTEGER freq, counter;
        if (!QueryPerformanceFrequency(&freq) || !QueryPerformanceCounter(&counter)) abort();
        const uint64_t ticks = (uint64_t)counter.QuadPart;
        const uint64_t hz = (uint64_t)freq.QuadPart;
        if (hz == 10000000ULL) return (int64_t)(ticks * 100ULL);
        // Only scale the subsecond remainder. Scaling all ticks first
        // overflows after about 31 minutes at 10 MHz.
        return (int64_t)((ticks / hz) * 1000000000ULL
                       + (ticks % hz) * 1000000000ULL / hz);
    #else
        struct timespec ts;
        if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) abort();
        return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
    #endif

// @binding __systemtime_now_ns
    #if defined(_WIN32) || defined(_WIN64)
        FILETIME ft;
        GetSystemTimeAsFileTime(&ft);
        ULARGE_INTEGER uli;
        uli.LowPart = ft.dwLowDateTime;
        uli.HighPart = ft.dwHighDateTime;
        return (int64_t)(uli.QuadPart - 116444736000000000ULL) * 100;
    #else
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        return (int64_t)ts.tv_sec * 1000000000LL + ts.tv_nsec;
    #endif

// @binding __sleep_ns
    if (ns <= 0) return;
    #if defined(_WIN32) || defined(_WIN64)
        DWORD ms = (DWORD)((ns + 999999) / 1000000);
        Sleep(ms);
    #else
        struct timespec ts;
        ts.tv_sec = (time_t)(ns / 1000000000LL);
        ts.tv_nsec = (long)(ns % 1000000000LL);
        nanosleep(&ts, NULL);
    #endif

// @binding __localtime_offset_minutes
    #if defined(_WIN32) || defined(_WIN64)
        TIME_ZONE_INFORMATION tzi;
        GetTimeZoneInformation(&tzi);
        return -(int32_t)tzi.Bias;
    #else
        time_t now = time(NULL);
        struct tm tm_local;
        localtime_r(&now, &tm_local);
        return (int32_t)(tm_local.tm_gmtoff / 60);
    #endif

// ===== legacy domain: os =====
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
