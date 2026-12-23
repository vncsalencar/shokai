#define TLS_LOADER
#include "shk.h"
#include "tls.h"
#ifndef _WIN32
#include <dlfcn.h>
#include <pthread.h>
#endif

static Tls table;
static const Tls *loaded;

const Tls *shk_tls_load(void) {
    const Tls *got = __atomic_load_n(&loaded, __ATOMIC_ACQUIRE);
    if (got) return got;
#ifdef _WIN32
    shk_fail("TLS isn't supported on Windows yet");
    return NULL;
#else
    static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
    const char *missing = NULL;
    pthread_mutex_lock(&lock);
    if (!loaded) {
#define TEXT_(v) #v
#define TEXT(v) TEXT_(v)
#ifdef __APPLE__
        void *lib = dlopen("libssl." TEXT(OPENSSL_SHLIB_VERSION) ".dylib", RTLD_LAZY | RTLD_LOCAL);
#else
        void *lib = dlopen("libssl.so." TEXT(OPENSSL_SHLIB_VERSION), RTLD_LAZY | RTLD_LOCAL);
#endif
        if (!lib) missing = dlerror();
        // libssl brings libcrypto along, and `dlsym` looks in both.
#define X(name) \
        if (lib && !missing && !(table.name = (__typeof__(table.name))dlsym(lib, #name))) missing = "it has no " #name;
        TLS_FUNCTIONS(X)
#undef X
        if (missing) shk_fail("OpenSSL couldn't be loaded: %s", missing);
        else __atomic_store_n(&loaded, &table, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&lock);
    return missing ? NULL : &table;
#endif
}

const Tls *shk_tls(void) {
    const Tls *got = __atomic_load_n(&loaded, __ATOMIC_ACQUIRE);
    if (got || (got = shk_tls_load())) return got;
    fputs("shokai: OpenSSL couldn't be loaded\n", stderr);
    exit(1);
}
