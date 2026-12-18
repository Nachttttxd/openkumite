// Minimal Vulkan loader shim: exports the entry points ash/wgpu dlopens from
// libvulkan.so and forwards them to PanVK's ICD interface
// (libvulkan_panfrost.so, DT_NEEDED). Test-only.
typedef void *PFN_vkVoidFunction;
extern PFN_vkVoidFunction vk_icdGetInstanceProcAddr(void *instance, const char *name);

__attribute__((visibility("default"))) PFN_vkVoidFunction
vkGetInstanceProcAddr(void *instance, const char *name) {
    return vk_icdGetInstanceProcAddr(instance, name);
}

typedef int (*PFN_create)(const void *, const void *, void **);
__attribute__((visibility("default"))) int
vkCreateInstance(const void *info, const void *alloc, void **instance) {
    PFN_create f = (PFN_create)vk_icdGetInstanceProcAddr(0, "vkCreateInstance");
    return f ? f(info, alloc, instance) : -3; // VK_ERROR_INITIALIZATION_FAILED
}

typedef int (*PFN_enum_ver)(unsigned int *);
__attribute__((visibility("default"))) int
vkEnumerateInstanceVersion(unsigned int *version) {
    PFN_enum_ver f = (PFN_enum_ver)vk_icdGetInstanceProcAddr(0, "vkEnumerateInstanceVersion");
    if (f) return f(version);
    *version = (1u << 22) | (3u << 12); // 1.3.0
    return 0;
}

typedef int (*PFN_enum_ext)(const char *, unsigned int *, void *);
__attribute__((visibility("default"))) int
vkEnumerateInstanceExtensionProperties(const char *layer, unsigned int *count, void *props) {
    PFN_enum_ext f = (PFN_enum_ext)vk_icdGetInstanceProcAddr(0, "vkEnumerateInstanceExtensionProperties");
    return f ? f(layer, count, props) : -3;
}

typedef int (*PFN_enum_layer)(unsigned int *, void *);
__attribute__((visibility("default"))) int
vkEnumerateInstanceLayerProperties(unsigned int *count, void *props) {
    PFN_enum_layer f = (PFN_enum_layer)vk_icdGetInstanceProcAddr(0, "vkEnumerateInstanceLayerProperties");
    if (f) return f(count, props);
    *count = 0;
    return 0;
}
