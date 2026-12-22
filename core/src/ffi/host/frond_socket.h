#ifndef FROND_HOST_SOCKET_H
#define FROND_HOST_SOCKET_H

#include <stdint.h>

#if defined(_WIN32) || defined(_WIN64)
#include <winsock2.h>
#include <ws2tcpip.h>

static int frond_net_set_nonblocking(SOCKET fd, int enabled) {
    u_long mode = enabled ? 1ul : 0ul;
    return ioctlsocket(fd, FIONBIO, &mode) == 0;
}

static int frond_net_would_block(void) {
    int error = WSAGetLastError();
    return error == WSAEWOULDBLOCK || error == WSAEINTR;
}

static int frond_net_connect_pending(void) {
    int error = WSAGetLastError();
    return error == WSAEWOULDBLOCK || error == WSAEINPROGRESS ||
           error == WSAEALREADY || error == WSAEINTR;
}

static int frond_net_connect_status(SOCKET fd) {
    WSAPOLLFD descriptor;
    descriptor.fd = fd;
    descriptor.events = POLLWRNORM;
    descriptor.revents = 0;
    int ready = WSAPoll(&descriptor, 1, 0);
    if (ready == 0) return 0;
    if (ready == SOCKET_ERROR) return WSAGetLastError() == WSAEINTR ? 0 : -1;
    if (descriptor.revents & POLLNVAL) return -1;
    int error = 0;
    int size = sizeof(error);
    if (getsockopt(fd, SOL_SOCKET, SO_ERROR, (char *)&error, &size) == SOCKET_ERROR)
        return -1;
    if (error != 0) {
        WSASetLastError(error);
        return -1;
    }
    if (!(descriptor.revents & (POLLWRNORM | POLLERR | POLLHUP))) return 0;
    return descriptor.revents & (POLLERR | POLLHUP) ? -1 : 1;
}

#else
#include <sys/types.h>
#include <sys/socket.h>
#include <poll.h>
#include <fcntl.h>
#include <errno.h>

static int frond_net_set_nonblocking(int fd, int enabled) {
#if defined(SO_NOSIGPIPE) && !defined(MSG_NOSIGNAL)
    int no_sigpipe = 1;
    if (setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &no_sigpipe, sizeof(no_sigpipe)) != 0)
        return 0;
#endif
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0) return 0;
    int updated = enabled ? (flags | O_NONBLOCK) : (flags & ~O_NONBLOCK);
    return fcntl(fd, F_SETFL, updated) == 0;
}

static int frond_net_send_flags(void) {
#ifdef MSG_NOSIGNAL
    return MSG_NOSIGNAL;
#else
    return 0;
#endif
}

static int frond_net_would_block(void) {
    return errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR;
}

static int frond_net_connect_pending(void) {
    return errno == EINPROGRESS || errno == EALREADY || errno == EAGAIN ||
           errno == EWOULDBLOCK || errno == EINTR;
}

static int frond_net_connect_status(int fd) {
    struct pollfd descriptor;
    descriptor.fd = fd;
    descriptor.events = POLLOUT;
    descriptor.revents = 0;
    int ready = poll(&descriptor, 1, 0);
    if (ready == 0) return 0;
    if (ready < 0) return errno == EINTR ? 0 : -1;
    if (descriptor.revents & POLLNVAL) return -1;
    int error = 0;
    socklen_t size = sizeof(error);
    if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &size) != 0) return -1;
    if (error != 0) {
        errno = error;
        return -1;
    }
    if (!(descriptor.revents & (POLLOUT | POLLERR | POLLHUP))) return 0;
    return descriptor.revents & (POLLERR | POLLHUP) ? -1 : 1;
}
#endif

#endif
