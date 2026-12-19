// Generalized Vulkan loader shim for an imported custom driver (Mali/PanVK
// route; Adreno uses libadrenotools instead — see custom_driver.rs).
//
// wgpu-hal (vendored) loads this shim by absolute path from nativeLibraryDir
// (OPENKUMITE_DRIVER_SHIM). The shim reads OPENKUMITE_DRIVER_CONF (written by
// custom_driver.rs: line 1 = absolute path of the imported ICD .so in
// app-private internal storage, line 2 = driver name), dlopens that ICD, and
// forwards the entry points ash/wgpu needs to its vk_icdGetInstanceProcAddr
// (or vkGetInstanceProcAddr if the ICD exports that instead).
//
// If the config or the ICD cannot be loaded, it falls back to the system
// libvulkan.so so the game still boots on the vendor driver; the crash
// marker (custom_driver.rs) still governs auto-disable, and the log's GPU
// adapter line is the proof of which driver actually loaded.
//
// Built by packaging/android/build.sh with $ORIGIN rpath, SONAME
// libokdrivershim.so. No DT_NEEDED on the imported driver: it is not known
// at build time and lives in internal storage, not beside the shim.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef void *PFN_vkVoidFunction;
typedef PFN_vkVoidFunction (*PFN_get_proc)(void *instance, const char *name);

static PFN_get_proc g_get_proc = NULL;
static int g_tried = 0;

static PFN_get_proc load_custom(void) {
    const char *conf = getenv("OPENKUMITE_DRIVER_CONF");
    if (!conf) return NULL;
    FILE *f = fopen(conf, "r");
    if (!f) return NULL;
    char path[1024];
    if (!fgets(path, sizeof(path), f)) {
        fclose(f);
        return NULL;
    }
    fclose(f);
    path[strcspn(path, "\r\n")] = '\0';
    if (path[0] != '/') return NULL; // absolute internal-storage path only
    void *handle = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!handle) return NULL;
    PFN_get_proc p = (PFN_get_proc)dlsym(handle, "vk_icdGetInstanceProcAddr");
    if (!p) p = (PFN_get_proc)dlsym(handle, "vkGetInstanceProcAddr");
    return p;
}

static PFN_get_proc load_system(void) {
    void *handle = dlopen("libvulkan.so", RTLD_NOW | RTLD_LOCAL);
    if (!handle) return NULL;
    return (PFN_get_proc)dlsym(handle, "vkGetInstanceProcAddr");
}

static PFN_get_proc get_proc(void) {
    if (!g_tried) {
        g_tried = 1;
        g_get_proc = load_custom();
        if (!g_get_proc) g_get_proc = load_system();
    }
    return g_get_proc;
}

__attribute__((visibility("default"))) PFN_vkVoidFunction
vkGetInstanceProcAddr(void *instance, const char *name) {
    PFN_get_proc p = get_proc();
    return p ? p(instance, name) : NULL;
}

typedef int (*PFN_create)(const void *, const void *, void **);
__attribute__((visibility("default"))) int
vkCreateInstance(const void *info, const void *alloc, void **instance) {
    PFN_create f = (PFN_create)vkGetInstanceProcAddr(0, "vkCreateInstance");
    return f ? f(info, alloc, instance) : -3; // VK_ERROR_INITIALIZATION_FAILED
}

typedef int (*PFN_enum_ver)(unsigned int *);
__attribute__((visibility("default"))) int
vkEnumerateInstanceVersion(unsigned int *version) {
    PFN_enum_ver f = (PFN_enum_ver)vkGetInstanceProcAddr(0, "vkEnumerateInstanceVersion");
    if (f) return f(version);
    *version = (1u << 22) | (3u << 12); // 1.3.0
    return 0;
}

typedef int (*PFN_enum_ext)(const char *, unsigned int *, void *);
__attribute__((visibility("default"))) int
vkEnumerateInstanceExtensionProperties(const char *layer, unsigned int *count, void *props) {
    PFN_enum_ext f = (PFN_enum_ext)vkGetInstanceProcAddr(0, "vkEnumerateInstanceExtensionProperties");
    return f ? f(layer, count, props) : -3;
}

typedef int (*PFN_enum_layer)(unsigned int *, void *);
__attribute__((visibility("default"))) int
vkEnumerateInstanceLayerProperties(unsigned int *count, void *props) {
    PFN_enum_layer f = (PFN_enum_layer)vkGetInstanceProcAddr(0, "vkEnumerateInstanceLayerProperties");
    if (f) return f(count, props);
    *count = 0;
    return 0;
}
