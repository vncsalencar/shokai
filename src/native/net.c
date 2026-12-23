// Sockets, plain or with TLS. A blocking read can be interrupted from another
// thread, and picks up where it was afterwards.
#include "shk.h"
#include "tls.h"
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

typedef struct {
    int fd;
    int wake[2]; // an interrupt writes here
    int timeout_ms; // for each read or write; 0 waits for ever
    SSL *ssl;
    SSL_CTX *ctx;
    int stop; // why the last wait ended: INTERRUPTED or TIMED_OUT
    // SQL Server wraps the TLS handshake in its own packets.
    bool tds;
    uint8_t *tds_out;
    size_t tds_len, tds_cap, tds_left;
} Net;

enum { INTERRUPTED = 1, TIMED_OUT };

static void set_nonblocking(int fd) {
    fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
}

// Waits for the socket. False when interrupted or timed out.
static bool wait_for(Net *n, short events) {
    struct pollfd fds[2] = {{n->fd, events, 0}, {n->wake[0], POLLIN, 0}};
    n->stop = 0;
    for (;;) {
        // Only a read gives way to an interrupt; half a message can't be left.
        int r = poll(fds, events == POLLIN ? 2 : 1, n->timeout_ms ? n->timeout_ms : -1);
        if (r < 0 && errno == EINTR) continue;
        if (r == 0) { n->stop = TIMED_OUT; return false; }
        if (events == POLLIN && (fds[1].revents & POLLIN)) {
            char drain[64];
            while (read(n->wake[0], drain, sizeof drain) > 0) {}
            n->stop = INTERRUPTED;
            return false;
        }
        return true;
    }
}

static ssize_t raw_read(Net *n, void *buf, size_t len) {
    for (;;) {
        ssize_t r = recv(n->fd, buf, len, 0);
        if (r >= 0) return r;
        if (errno == EINTR) continue;
        if (errno != EAGAIN && errno != EWOULDBLOCK) return -1;
        if (!wait_for(n, POLLIN)) return -1;
    }
}

static bool raw_write(Net *n, const uint8_t *buf, size_t len) {
    while (len) {
        ssize_t r = send(n->fd, buf, len, MSG_NOSIGNAL);
        if (r > 0) { buf += r; len -= (size_t)r; continue; }
        if (r < 0 && errno == EINTR) continue;
        if (r < 0 && errno != EAGAIN && errno != EWOULDBLOCK) return false;
        if (!wait_for(n, POLLOUT)) return false;
    }
    return true;
}

static bool raw_read_all(Net *n, uint8_t *buf, size_t len) {
    while (len) {
        ssize_t r = raw_read(n, buf, len);
        if (r <= 0) return false;
        buf += r;
        len -= (size_t)r;
    }
    return true;
}

static int bio_write(BIO *b, const char *buf, int len) {
    Net *n = BIO_get_data(b);
    if (len <= 0) return 0;
    if (n->tds) {
        if (n->tds_len + (size_t)len > n->tds_cap) {
            n->tds_cap = (n->tds_len + (size_t)len) * 2;
            n->tds_out = realloc(n->tds_out, n->tds_cap);
            if (!n->tds_out) abort();
        }
        memcpy(n->tds_out + n->tds_len, buf, (size_t)len);
        n->tds_len += (size_t)len;
        return len;
    }
    return raw_write(n, (const uint8_t *)buf, (size_t)len) ? len : -1;
}

static bool tds_flush(Net *n) {
    size_t at = 0;
    while (at < n->tds_len) {
        size_t part = n->tds_len - at;
        if (part > 4088) part = 4088;
        size_t total = part + 8;
        uint8_t head[8] = {0x12, at + part == n->tds_len, (uint8_t)(total >> 8), (uint8_t)total, 0, 0, 0, 0};
        if (!raw_write(n, head, 8) || !raw_write(n, n->tds_out + at, part)) return false;
        at += part;
    }
    n->tds_len = 0;
    return true;
}

static int bio_read(BIO *b, char *buf, int len) {
    Net *n = BIO_get_data(b);
    BIO_clear_retry_flags(b);
    if (len <= 0) return 0;
    if (n->tds) {
        if (!tds_flush(n)) return -1;
        while (!n->tds_left) {
            uint8_t head[8];
            if (!raw_read_all(n, head, 8)) return -1;
            size_t total = (size_t)head[2] << 8 | head[3];
            if (total < 8) return -1;
            n->tds_left = total - 8;
        }
        if ((size_t)len > n->tds_left) len = (int)n->tds_left;
    }
    ssize_t r = raw_read(n, buf, (size_t)len);
    if (r < 0 && n->stop == INTERRUPTED) BIO_set_retry_read(b);
    if (r > 0 && n->tds) n->tds_left -= (size_t)r;
    return (int)r;
}

static long bio_ctrl(BIO *b, int cmd, long num, void *ptr) {
    (void)num; (void)ptr;
    if (cmd == BIO_CTRL_FLUSH) {
        Net *n = BIO_get_data(b);
        return !n->tds || tds_flush(n);
    }
    return 0;
}

static BIO_METHOD *bio_method(void) {
    static BIO_METHOD *method;
    static pthread_mutex_t once = PTHREAD_MUTEX_INITIALIZER;
    pthread_mutex_lock(&once);
    if (!method) {
        method = BIO_meth_new(BIO_get_new_index() | BIO_TYPE_SOURCE_SINK, "shokai");
        BIO_meth_set_write(method, bio_write);
        BIO_meth_set_read(method, bio_read);
        BIO_meth_set_ctrl(method, bio_ctrl);
    }
    pthread_mutex_unlock(&once);
    return method;
}

static void net_free(Net *n) {
    if (n->ssl) SSL_free(n->ssl);
    if (n->ctx) SSL_CTX_free(n->ctx);
    if (n->fd >= 0) close(n->fd);
    if (n->wake[0] >= 0) close(n->wake[0]);
    if (n->wake[1] >= 0) close(n->wake[1]);
    free(n->tds_out);
    free(n);
}

// Connects one address, within the timeout. The socket, or -1 with errno.
static int connect_one(int family, const struct sockaddr *addr, socklen_t len, int timeout_ms) {
    int fd = socket(family, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    set_nonblocking(fd);
    if (connect(fd, addr, len) < 0) {
        if (errno != EINPROGRESS) { int e = errno; close(fd); errno = e; return -1; }
        struct pollfd p = {fd, POLLOUT, 0};
        int r;
        do r = poll(&p, 1, timeout_ms); while (r < 0 && errno == EINTR);
        int e = ETIMEDOUT;
        socklen_t el = sizeof e;
        if (r > 0) getsockopt(fd, SOL_SOCKET, SO_ERROR, &e, &el);
        if (e) { close(fd); errno = e; return -1; }
    }
    return fd;
}

// A connection to host and port, or to a Unix socket when `path` is given.
// 0 when it failed.
uint64_t shk_net_connect(const uint8_t *host, size_t host_len, int32_t port,
                         const uint8_t *path, size_t path_len, int32_t timeout_ms) {
    // Even without TLS, signing in takes its hashes.
    if (!shk_tls_load()) return 0;
    int fd = -1;
    if (path_len) {
        struct sockaddr_un un = {.sun_family = AF_UNIX};
        if (path_len >= sizeof un.sun_path) return shk_fail("the socket's path is too long");
        memcpy(un.sun_path, path, path_len);
        socklen_t len = sizeof un;
        // `@name` is an abstract socket: a NUL, then a name that ends where the address does.
        if (path[0] == '@') {
            un.sun_path[0] = 0;
            len = (socklen_t)(offsetof(struct sockaddr_un, sun_path) + path_len);
        }
        fd = connect_one(AF_UNIX, (struct sockaddr *)&un, len, timeout_ms);
        if (fd < 0) return shk_fail("couldn't connect to %.*s: %s", (int)path_len, (const char *)path, strerror(errno));
    } else {
        char *name = shk_cstr(host, host_len), service[16];
        snprintf(service, sizeof service, "%d", port);
        struct addrinfo hints = {.ai_socktype = SOCK_STREAM}, *list = NULL;
        int r = getaddrinfo(name, service, &hints, &list);
        if (r) {
            shk_fail("couldn't find the host %s: %s", name, gai_strerror(r));
            free(name);
            return 0;
        }
        int error = 0;
        for (struct addrinfo *a = list; a && fd < 0; a = a->ai_next) {
            fd = connect_one(a->ai_family, a->ai_addr, a->ai_addrlen, timeout_ms);
            if (fd < 0 && (!error || errno == ECONNREFUSED)) error = errno;
        }
        freeaddrinfo(list);
        if (fd < 0) {
            shk_fail("couldn't connect to %s:%d: %s", name, port, strerror(error));
            free(name);
            return 0;
        }
        free(name);
        int one = 1;
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
        setsockopt(fd, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof one);
    }
    Net *n = calloc(1, sizeof *n);
    if (!n) abort();
    n->fd = fd;
    n->timeout_ms = timeout_ms;
    if (pipe(n->wake)) {
        n->wake[0] = n->wake[1] = -1;
        net_free(n);
        return shk_fail("couldn't make a pipe: %s", strerror(errno));
    }
    set_nonblocking(n->wake[0]);
    set_nonblocking(n->wake[1]);
    return shk_put(SHK_NET, n);
}

static const char *ssl_reason(void) {
    static _Thread_local char buf[256];
    unsigned long e = ERR_peek_last_error();
    const char *reason = e ? ERR_reason_error_string(e) : NULL;
    if (reason) snprintf(buf, sizeof buf, "%s", reason);
    else snprintf(buf, sizeof buf, "the server closed the connection");
    ERR_clear_error();
    return buf;
}

// Modes: 1 accepts any certificate, 2 checks its chain, 3 its chain and name.
// `tds` is 1 for SQL Server's handshake inside its own packets, and 2 for its
// `strict` one, before any.
int32_t shk_net_tls(uint64_t id, int32_t mode, int32_t tds, const uint8_t *name, size_t name_len,
                    const uint8_t *ca, size_t ca_len, const uint8_t *cert, size_t cert_len,
                    const uint8_t *key, size_t key_len) {
    Net *n = shk_get(SHK_NET, id);
    if (!n) return shk_fail("the connection is closed");
    char *host = shk_cstr(name, name_len), *ca_file = shk_cstr(ca, ca_len);
    char *cert_file = shk_cstr(cert, cert_len), *key_file = shk_cstr(key, key_len);
    int32_t ok = 0;
    ERR_clear_error();
    n->ctx = SSL_CTX_new(TLS_client_method());
    if (!n->ctx) { shk_fail("couldn't start TLS: %s", ssl_reason()); goto done; }
    SSL_CTX_set_min_proto_version(n->ctx, TLS1_2_VERSION);
    if (mode >= 2) {
        SSL_CTX_set_verify(n->ctx, SSL_VERIFY_PEER, NULL);
        if (ca_len) {
            if (SSL_CTX_load_verify_locations(n->ctx, ca_file, NULL) != 1) {
                shk_fail("couldn't read the CA file %s: %s", ca_file, ssl_reason());
                goto done;
            }
        } else {
            // OpenSSL's own default may point nowhere, as under Nix.
            SSL_CTX_set_default_verify_paths(n->ctx);
            static const char *const bundles[] = {
                "/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt",
                "/etc/ssl/cert.pem", "/etc/ssl/ca-bundle.pem"};
            for (size_t i = 0; i < sizeof bundles / sizeof *bundles; i++)
                if (access(bundles[i], R_OK) == 0 && SSL_CTX_load_verify_locations(n->ctx, bundles[i], NULL) == 1) break;
            ERR_clear_error();
        }
    }
    if (cert_len || key_len) {
        if (SSL_CTX_use_certificate_chain_file(n->ctx, cert_file) != 1) {
            shk_fail("couldn't read the client certificate %s: %s", cert_file, ssl_reason());
            goto done;
        }
        if (SSL_CTX_use_PrivateKey_file(n->ctx, key_file, SSL_FILETYPE_PEM) != 1) {
            shk_fail("couldn't read the client key %s: %s", key_file, ssl_reason());
            goto done;
        }
        if (SSL_CTX_check_private_key(n->ctx) != 1) {
            shk_fail("the client certificate and key don't go together");
            goto done;
        }
    }
    n->ssl = SSL_new(n->ctx);
    if (!n->ssl) { shk_fail("couldn't start TLS: %s", ssl_reason()); goto done; }
    unsigned char ip[16];
    bool is_ip = inet_pton(AF_INET, host, ip) == 1 || inet_pton(AF_INET6, host, ip) == 1;
    if (*host && !is_ip) SSL_set_tlsext_host_name(n->ssl, host);
    if (mode == 3) {
        X509_VERIFY_PARAM *param = SSL_get0_param(n->ssl);
        if (is_ip) X509_VERIFY_PARAM_set1_ip_asc(param, host);
        else SSL_set1_host(n->ssl, host);
    }
    BIO *bio = BIO_new(bio_method());
    BIO_set_data(bio, n);
    BIO_set_init(bio, 1);
    SSL_set_bio(n->ssl, bio, bio);
    // SQL Server's handshake goes inside its packets, which TLS 1.3's later
    // messages wouldn't.
    if (tds == 1) SSL_set_max_proto_version(n->ssl, TLS1_2_VERSION);
    if (tds == 2) SSL_set_alpn_protos(n->ssl, (const unsigned char *)"\x07tds/8.0", 8);
    n->tds = tds == 1;
    int r;
    do r = SSL_connect(n->ssl); while (r != 1 && SSL_get_error(n->ssl, r) == SSL_ERROR_WANT_READ);
    if (r == 1 && n->tds) tds_flush(n);
    n->tds = false;
    if (r != 1) {
        long verify = SSL_get_verify_result(n->ssl);
        if (mode >= 2 && verify != X509_V_OK)
            shk_fail("the server's certificate isn't trusted: %s", X509_verify_cert_error_string(verify));
        else if (n->stop == TIMED_OUT) shk_fail("TLS with the server timed out");
        else shk_fail("TLS with the server failed: %s", ssl_reason());
        ERR_clear_error();
        goto done;
    }
    ok = 1;
done:
    free(host); free(ca_file); free(cert_file); free(key_file);
    return ok;
}

// The hash of the server's certificate, for SCRAM's channel binding.
int64_t shk_net_cert_hash(uint64_t id, uint8_t *out, size_t cap) {
    Net *n = shk_get(SHK_NET, id);
    X509 *cert = n && n->ssl ? SSL_get1_peer_certificate(n->ssl) : NULL;
    if (!cert) return 0;
    int digest = NID_undef;
    OBJ_find_sigid_algs(X509_get_signature_nid(cert), &digest, NULL);
    const EVP_MD *md = digest == NID_md5 || digest == NID_sha1 || digest == NID_undef
        ? EVP_sha256() : EVP_get_digestbynid(digest);
    unsigned char hash[EVP_MAX_MD_SIZE];
    unsigned len = 0;
    if (md) X509_digest(cert, md, hash, &len);
    X509_free(cert);
    return shk_out((char *)hash, len, out, cap);
}

// Reads what there is, waiting for some. 0 at the end, -1 when it failed,
// -2 when it was interrupted.
int64_t shk_net_read(uint64_t id, uint8_t *out, size_t cap) {
    Net *n = shk_get(SHK_NET, id);
    if (!n) { shk_fail("the connection is closed"); return -1; }
    n->stop = 0;
    // Rows can come faster than they are read, so that no read ever waits.
    struct pollfd woken = {n->wake[0], POLLIN, 0};
    if (poll(&woken, 1, 0) == 1) {
        char drain[64];
        while (read(n->wake[0], drain, sizeof drain) > 0) {}
        return -2;
    }
    int64_t r;
    if (n->ssl) {
        ERR_clear_error();
        int got = SSL_read(n->ssl, out, cap > 1 << 30 ? 1 << 30 : (int)cap);
        if (got > 0) return got;
        int why = SSL_get_error(n->ssl, got);
        if (why == SSL_ERROR_ZERO_RETURN) return 0;
        r = why == SSL_ERROR_SYSCALL && !n->stop && errno == 0 ? 0 : -1;
    } else {
        r = raw_read(n, out, cap);
    }
    if (r >= 0) return r;
    if (n->stop == INTERRUPTED) return -2;
    if (n->stop == TIMED_OUT) shk_fail("the server took too long to answer");
    else shk_fail("the connection was lost: %s", n->ssl ? ssl_reason() : strerror(errno));
    return -1;
}

int32_t shk_net_write(uint64_t id, const uint8_t *buf, size_t len) {
    Net *n = shk_get(SHK_NET, id);
    if (!n) return shk_fail("the connection is closed");
    bool ok = true;
    if (n->ssl) {
        while (ok && len) {
            ERR_clear_error();
            int r = SSL_write(n->ssl, buf, len > 1 << 30 ? 1 << 30 : (int)len);
            if (r > 0) { buf += r; len -= (size_t)r; }
            else if (SSL_get_error(n->ssl, r) != SSL_ERROR_WANT_READ) ok = false;
        }
    } else {
        ok = raw_write(n, buf, len);
    }
    if (!ok) shk_fail("the connection was lost: %s", n->ssl ? ssl_reason() : strerror(errno));
    return ok;
}

void shk_net_timeout(uint64_t id, int32_t ms) {
    Net *n = shk_get(SHK_NET, id);
    if (n) n->timeout_ms = ms;
}

static void wake(void *object) {
    Net *n = object;
    if (write(n->wake[1], "x", 1) < 0) {}
}
// Makes the read waiting now, or the next one to wait, return -2.
int32_t shk_net_interrupt(uint64_t id) { return shk_with(SHK_NET, id, wake); }
// Forgets an interrupt nobody read, so it can't stop a later statement.
void shk_net_calm(uint64_t id) {
    Net *n = shk_get(SHK_NET, id);
    char drain[64];
    if (n) while (read(n->wake[0], drain, sizeof drain) > 0) {}
}

void shk_net_close(uint64_t id) {
    Net *n = shk_take(SHK_NET, id);
    if (!n) return;
    if (n->ssl) SSL_shutdown(n->ssl);
    net_free(n);
}

static const EVP_MD *digest_of(int32_t alg) {
    return alg == 1 ? EVP_md5() : alg == 2 ? EVP_sha1() : alg == 3 ? EVP_sha256() : EVP_sha512();
}
int64_t shk_digest(int32_t alg, const uint8_t *in, size_t len, uint8_t *out, size_t cap) {
    unsigned char hash[EVP_MAX_MD_SIZE];
    unsigned n = 0;
    if (!EVP_Digest(in, len, hash, &n, digest_of(alg), NULL)) return 0;
    return shk_out((char *)hash, n, out, cap);
}
int64_t shk_hmac(int32_t alg, const uint8_t *key, size_t key_len, const uint8_t *in, size_t len, uint8_t *out, size_t cap) {
    unsigned char hash[EVP_MAX_MD_SIZE];
    unsigned n = 0;
    if (!HMAC(digest_of(alg), key_len ? (const void *)key : "", (int)key_len, in, len, hash, &n)) return 0;
    return shk_out((char *)hash, n, out, cap);
}
int32_t shk_pbkdf2(int32_t alg, const uint8_t *pass, size_t pass_len, const uint8_t *salt, size_t salt_len,
                   int32_t rounds, uint8_t *out, size_t cap) {
    return PKCS5_PBKDF2_HMAC((const char *)pass, (int)pass_len, salt, (int)salt_len, rounds, digest_of(alg), (int)cap, out);
}
int32_t shk_random(uint8_t *out, size_t cap) {
    for (size_t at = 0; at < cap; at += 256)
        if (getentropy(out + at, cap - at < 256 ? cap - at : 256) != 0) return 0;
    return 1;
}

// Encrypts with a PEM public key, RSA-OAEP, as MySQL's password exchange does.
int64_t shk_rsa_oaep(const uint8_t *pem, size_t pem_len, const uint8_t *in, size_t len, uint8_t *out, size_t cap) {
    BIO *b = BIO_new_mem_buf(pem, (int)pem_len);
    EVP_PKEY *key = PEM_read_bio_PUBKEY(b, NULL, NULL, NULL);
    BIO_free(b);
    if (!key) return shk_fail("the server's public key can't be read");
    EVP_PKEY_CTX *ctx = EVP_PKEY_CTX_new(key, NULL);
    size_t n = cap;
    bool ok = ctx && EVP_PKEY_encrypt_init(ctx) == 1
        && EVP_PKEY_CTX_set_rsa_padding(ctx, RSA_PKCS1_OAEP_PADDING) == 1
        && EVP_PKEY_encrypt(ctx, out, &n, in, len) == 1;
    EVP_PKEY_CTX_free(ctx);
    EVP_PKEY_free(key);
    if (!ok) return shk_fail("couldn't encrypt the password: %s", ssl_reason());
    return (int64_t)n;
}

// Sends one datagram and waits for one back, trying each of the host's
// addresses. The answer's length, or -1 when it failed.
int64_t shk_datagram(const uint8_t *host, size_t host_len, int32_t port, const uint8_t *msg, size_t len,
                     int32_t timeout_ms, uint8_t *out, size_t cap) {
    char *name = shk_cstr(host, host_len), service[16];
    snprintf(service, sizeof service, "%d", port);
    struct addrinfo hints = {.ai_socktype = SOCK_DGRAM}, *list = NULL;
    int r = getaddrinfo(name, service, &hints, &list);
    if (r) {
        shk_fail("couldn't find the host %s: %s", name, gai_strerror(r));
        free(name);
        return -1;
    }
    free(name);
    ssize_t got = -1;
    shk_fail("no answer");
    for (struct addrinfo *a = list; a && got < 0; a = a->ai_next) {
        int fd = socket(a->ai_family, SOCK_DGRAM, 0);
        if (fd < 0) continue;
        set_nonblocking(fd);
        struct pollfd p = {fd, POLLIN, 0};
        // Connected, so only that address can answer.
        if (connect(fd, a->ai_addr, a->ai_addrlen) < 0 || send(fd, msg, len, 0) < 0) shk_fail("%s", strerror(errno));
        else if (poll(&p, 1, timeout_ms) <= 0) shk_fail("no answer");
        else if ((got = recv(fd, out, cap, 0)) < 0) shk_fail("%s", strerror(errno));
        close(fd);
    }
    freeaddrinfo(list);
    return got;
}

// This machine's name, which SQL Server lists with each session.
int64_t shk_hostname(uint8_t *out, size_t cap) {
    char name[256] = {0};
    gethostname(name, sizeof name - 1);
    return shk_out(name, strlen(name), out, cap);
}
