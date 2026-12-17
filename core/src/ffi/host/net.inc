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
