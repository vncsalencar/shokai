#define _POSIX_C_SOURCE 200809L
#define UI_LAZY_LOADER
#include "ui_linux.h"
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#if UI_LINUX_HAS_WGPU
#define UI_LAZY_GPU
#endif
#if UI_LINUX_HAS_TEXT
#define UI_LAZY_TEXT
#endif
#if UI_LINUX_HAS_ATSPI
#define UI_LAZY_DBUS
#endif
#include "lazy_linux.h"

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;

static void *open_library(const char *file) {
    void *lib = dlopen(file, RTLD_LAZY | RTLD_LOCAL);
    if (!lib) fprintf(stderr, "ui linux: %s\n", dlerror());
    return lib;
}

static bool find(void *lib, const char *name, void **out) {
    if (lib && !(*out = dlsym(lib, name))) fprintf(stderr, "ui linux: %s\n", dlerror());
    return *out != NULL;
}

#ifdef UI_LAZY_GPU
static UiGpuApi g_gpu;
static const UiGpuApi *g_gpu_loaded;

bool ui_lazy_gpu_ready(void) {
    if (__atomic_load_n(&g_gpu_loaded, __ATOMIC_ACQUIRE)) return true;
    pthread_mutex_lock(&g_lock);
    bool ok = true;
    if (!g_gpu_loaded) {
        void *lib;
        // wgpu opens the Vulkan loader by name but doesn't look where this program's libraries are.
        // Once it is loaded from there, the name is enough.
        (void)dlopen("libvulkan.so.1", RTLD_LAZY | RTLD_LOCAL);
#define X(name) ok = ok && find(lib, #name, (void **)&g_gpu.name);
        lib = open_library("libwgpu_native.so");
        UI_GPU_FUNCTIONS(X)
#undef X
        if (ok) __atomic_store_n(&g_gpu_loaded, &g_gpu, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&g_lock);
    return ok;
}

const UiGpuApi *ui_lazy_gpu(void) {
    const UiGpuApi *got = __atomic_load_n(&g_gpu_loaded, __ATOMIC_ACQUIRE);
    if (got) return got;
    if (ui_lazy_gpu_ready()) return &g_gpu;
    fputs("ui linux: a window needs wgpu-native and Vulkan\n", stderr);
    exit(1);
}
#endif

#ifdef UI_LAZY_TEXT
static UiTextApi g_text;
static const UiTextApi *g_text_loaded;

bool ui_lazy_text_ready(void) {
    if (__atomic_load_n(&g_text_loaded, __ATOMIC_ACQUIRE)) return true;
    pthread_mutex_lock(&g_lock);
    bool ok = true;
    if (!g_text_loaded) {
        void *lib;
#define X(name) ok = ok && find(lib, #name, (void **)&g_text.name);
        lib = open_library("libharfbuzz.so.0");
        UI_TEXT_FUNCTIONS_1(X)
        lib = open_library("libfontconfig.so.1");
        UI_TEXT_FUNCTIONS_2(X)
        lib = open_library("libfreetype.so.6");
        UI_TEXT_FUNCTIONS_3(X)
#undef X
        if (ok) __atomic_store_n(&g_text_loaded, &g_text, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&g_lock);
    return ok;
}

const UiTextApi *ui_lazy_text(void) {
    const UiTextApi *got = __atomic_load_n(&g_text_loaded, __ATOMIC_ACQUIRE);
    if (got) return got;
    if (ui_lazy_text_ready()) return &g_text;
    fputs("ui linux: a window needs the text libraries\n", stderr);
    exit(1);
}
#endif

#ifdef UI_LAZY_DBUS
static UiDbusApi g_dbus;
static const UiDbusApi *g_dbus_loaded;

bool ui_lazy_dbus_ready(void) {
    if (__atomic_load_n(&g_dbus_loaded, __ATOMIC_ACQUIRE)) return true;
    pthread_mutex_lock(&g_lock);
    bool ok = true;
    if (!g_dbus_loaded) {
        void *lib;
#define X(name) ok = ok && find(lib, #name, (void **)&g_dbus.name);
        lib = open_library("libdbus-1.so.3");
        UI_DBUS_FUNCTIONS(X)
#undef X
        if (ok) __atomic_store_n(&g_dbus_loaded, &g_dbus, __ATOMIC_RELEASE);
    }
    pthread_mutex_unlock(&g_lock);
    return ok;
}

const UiDbusApi *ui_lazy_dbus(void) {
    const UiDbusApi *got = __atomic_load_n(&g_dbus_loaded, __ATOMIC_ACQUIRE);
    if (got) return got;
    if (ui_lazy_dbus_ready()) return &g_dbus;
    fputs("ui linux: a window needs D-Bus\n", stderr);
    exit(1);
}
#endif
