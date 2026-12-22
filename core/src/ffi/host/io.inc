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
