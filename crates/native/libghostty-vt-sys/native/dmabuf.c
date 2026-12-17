// This fixed-slot export pool keeps GL objects on their owner context.
#define _GNU_SOURCE
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GL/glcorearb.h>
#include <gbm.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

struct gizmo_dmabuf { int fd; uint32_t width, height, stride, offset, fourcc; uint64_t modifier; int fence; };
struct export_stats { uint64_t allocations, reuses, submissions, allocated_bytes, peak_bytes, reuse_polls; };
struct slot {
    struct gbm_bo *bo;
    EGLImageKHR image;
    GLuint texture, draw;
    uint32_t width, height;
    int fd, fence;
    uint64_t bytes;
};
struct export_pool {
    struct gbm_device *gbm;
    int render_fd, poisoned;
    EGLDisplay display;
    GLuint read;
    GLint max_texture;
    uint32_t count;
    uint64_t budget;
    struct export_stats stats;
    struct slot slots[];
};
typedef void (*ImageTargetTexture)(GLenum, void *);
static _Thread_local char error_text[256];
static _Thread_local uint32_t error_kind;
uint32_t gizmo_dmabuf_error_kind(void) { return error_kind; }
const char *gizmo_dmabuf_error(void) { return error_text; }
static int fail(const char *message) {
    EGLint error = eglGetError();
    error_kind = error == EGL_CONTEXT_LOST ? 1 : error == EGL_BAD_ALLOC ? 3 : 0;
    snprintf(error_text, sizeof error_text, "%s (EGL %#x)", message, error);
    return 1;
}
static int fail_kind(uint32_t kind, const char *message) {
    int result = fail(message);
    if (!error_kind) error_kind = kind;
    return result;
}
static int gl_error(void) {
    PFNGLGETERRORPROC get = (PFNGLGETERRORPROC)eglGetProcAddress("glGetError");
    GLenum first = GL_NO_ERROR;
    if (!get) return fail("missing glGetError");
    for (;;) {
        GLenum error = get();
        if (error == GL_NO_ERROR) break;
        if (error == GL_CONTEXT_LOST) { first = error; break; }
        if (first == GL_NO_ERROR) first = error;
    }
    if (first == GL_NO_ERROR) return 0;
    snprintf(error_text, sizeof error_text, "DMA-BUF GL error %#x", first);
    error_kind = first == GL_CONTEXT_LOST ? 1 : first == GL_OUT_OF_MEMORY ? 3 : 2;
    return first == GL_CONTEXT_LOST ? 2 : 1;
}
#define LOAD(type, name) type name = (type)eglGetProcAddress(#name); if (!name) return fail_kind(4, "missing " #name)

// Zero timeout only. A sync_file is independent of EGL and remains pollable after teardown.
int gizmo_dmabuf_poll(int fd) {
    struct pollfd p = { .fd = fd, .events = POLLIN };
    int ready = poll(&p, 1, 0);
    if (ready < 0) return errno == EINTR ? 0 : -errno;
    if (p.revents & POLLNVAL) return -EBADF;
    if (p.revents & POLLERR) return -EIO;
    return ready && (p.revents & POLLIN) ? 1 : 0;
}
static int extension(const char *list, const char *name) {
    if (!list) return 0;
    size_t n = strlen(name);
    for (const char *p = list; (p = strstr(p, name)); p += n)
        if ((p == list || p[-1] == ' ') && (p[n] == 0 || p[n] == ' ')) return 1;
    return 0;
}
static void clear_slot(struct export_pool *pool, struct slot *slot, int lost) {
    if (!lost) {
        PFNGLDELETEFRAMEBUFFERSPROC delete_fbo = (PFNGLDELETEFRAMEBUFFERSPROC)eglGetProcAddress("glDeleteFramebuffers");
        PFNGLDELETETEXTURESPROC delete_texture = (PFNGLDELETETEXTURESPROC)eglGetProcAddress("glDeleteTextures");
        if (slot->draw) delete_fbo(1, &slot->draw);
        if (slot->texture) delete_texture(1, &slot->texture);
    }
    if (slot->image != EGL_NO_IMAGE_KHR) {
        PFNEGLDESTROYIMAGEKHRPROC destroy = (PFNEGLDESTROYIMAGEKHRPROC)eglGetProcAddress("eglDestroyImageKHR");
        destroy(pool->display, slot->image);
    }
    if (slot->fd >= 0) close(slot->fd);
    if (slot->fence >= 0) close(slot->fence);
    if (slot->bo) gbm_bo_destroy(slot->bo);
    pool->stats.allocated_bytes -= slot->bytes;
    memset(slot, 0, sizeof *slot); slot->fd = slot->fence = -1;
}
void gizmo_dmabuf_pool_free(struct export_pool *pool, int lost) {
    if (!pool) return;
    for (uint32_t i = 0; i < pool->count; ++i) clear_slot(pool, &pool->slots[i], lost);
    if (!lost && pool->read) {
        PFNGLDELETEFRAMEBUFFERSPROC destroy = (PFNGLDELETEFRAMEBUFFERSPROC)eglGetProcAddress("glDeleteFramebuffers");
        destroy(1, &pool->read);
    }
    if (pool->gbm) gbm_device_destroy(pool->gbm);
    if (pool->render_fd >= 0) close(pool->render_fd);
    free(pool);
}
int gizmo_dmabuf_pool_new(const char *node, uint32_t count, uint64_t budget, struct export_pool **out) {
    *out = NULL; error_text[0] = 0;
    if (!count || !budget) return fail_kind(5, "export pool requires positive slots and a positive byte budget");
    if (count > (SIZE_MAX - sizeof(struct export_pool)) / sizeof(struct slot))
        return fail_kind(6, "export pool allocation size overflows size_t");
    EGLDisplay display = eglGetCurrentDisplay();
    const char *extensions = eglQueryString(display, EGL_EXTENSIONS);
    if (!extension(extensions, "EGL_ANDROID_native_fence_sync")) return fail_kind(4, "EGL_ANDROID_native_fence_sync is required; no blocking fallback");
    LOAD(PFNEGLQUERYDISPLAYATTRIBEXTPROC, eglQueryDisplayAttribEXT);
    LOAD(PFNEGLQUERYDEVICESTRINGEXTPROC, eglQueryDeviceStringEXT);
    // Check all entry points before allocating resources.
    LOAD(PFNEGLCREATESYNCKHRPROC, eglCreateSyncKHR);
    LOAD(PFNEGLDESTROYSYNCKHRPROC, eglDestroySyncKHR);
    LOAD(PFNEGLDUPNATIVEFENCEFDANDROIDPROC, eglDupNativeFenceFDANDROID);
    LOAD(PFNEGLCREATEIMAGEKHRPROC, eglCreateImageKHR);
    LOAD(PFNEGLDESTROYIMAGEKHRPROC, eglDestroyImageKHR);
    LOAD(PFNGLDELETEFRAMEBUFFERSPROC, glDeleteFramebuffers);
    LOAD(PFNGLDELETETEXTURESPROC, glDeleteTextures);
    LOAD(PFNGLGETINTEGERVPROC, glGetIntegerv);
    GLint max_texture = 0;
    glGetIntegerv(GL_MAX_TEXTURE_SIZE, &max_texture);
    int limit_error = gl_error();
    if (limit_error) return limit_error;
    if (max_texture <= 0) return fail("invalid GL_MAX_TEXTURE_SIZE");
    EGLAttrib device;
    if (!eglQueryDisplayAttribEXT(display, EGL_DEVICE_EXT, &device)) return fail("cannot query producer EGL device");
    const char *producer = eglQueryDeviceStringEXT((EGLDeviceEXT)device, EGL_DRM_RENDER_NODE_FILE_EXT);
    struct stat a, b;
    if (!producer || stat(producer, &a) || stat(node, &b) || a.st_rdev != b.st_rdev)
        return fail_kind(5, "producer EGL device and requested DRM render node differ");
    struct export_pool *pool = calloc(1, sizeof *pool + count * sizeof(struct slot));
    if (!pool) return fail_kind(3, "cannot allocate export pool");
    pool->display = display; pool->count = count; pool->budget = budget; pool->render_fd = -1;
    pool->max_texture = max_texture;
    for (uint32_t i = 0; i < count; ++i) pool->slots[i].fd = pool->slots[i].fence = -1;
    pool->render_fd = open(node, O_RDWR | O_CLOEXEC);
    if (pool->render_fd >= 0) pool->gbm = gbm_create_device(pool->render_fd);
    if (!pool->gbm) { gizmo_dmabuf_pool_free(pool, 0); return fail("cannot open GBM render device"); }
    *out = pool;
    return 0;
}
// Only Rust's idle lease array permits eviction. A dropped producer still needs a ready fence.
static void reclaim_idle(struct export_pool *pool, struct slot *selected, const uint8_t *idle) {
    for (uint32_t i = 0; i < pool->count; ++i) {
        struct slot *slot = &pool->slots[i];
        if (slot == selected || !idle[i]) continue;
        if (slot->fence >= 0) {
            pool->stats.reuse_polls += 1;
            if (gizmo_dmabuf_poll(slot->fence) != 1) continue;
        }
        clear_slot(pool, slot, 0);
    }
}
static int allocate_slot(struct export_pool *pool, struct slot *s, uint32_t width, uint32_t height, const uint8_t *idle) {
    LOAD(PFNEGLCREATEIMAGEKHRPROC, eglCreateImageKHR);
    LOAD(PFNGLGENTEXTURESPROC, glGenTextures);
    LOAD(PFNGLBINDTEXTUREPROC, glBindTexture);
    LOAD(ImageTargetTexture, glEGLImageTargetTexture2DOES);
    LOAD(PFNGLGENFRAMEBUFFERSPROC, glGenFramebuffers);
    LOAD(PFNGLBINDFRAMEBUFFERPROC, glBindFramebuffer);
    LOAD(PFNGLFRAMEBUFFERTEXTURE2DPROC, glFramebufferTexture2D);
    LOAD(PFNGLCHECKFRAMEBUFFERSTATUSPROC, glCheckFramebufferStatus);
    clear_slot(pool, s, 0);
    // Dimensions are checked against GLsizei before this multiplication.
    const uint64_t minimum_bytes = (uint64_t)width * height * 4;
    if (minimum_bytes > pool->budget - pool->stats.allocated_bytes)
        reclaim_idle(pool, s, idle);
    if (minimum_bytes > pool->budget) {
        fail_kind(6, "one export frame exceeds the pool byte capacity"); return 4;
    }
    if (minimum_bytes > pool->budget - pool->stats.allocated_bytes) return 3;
    const uint64_t modifier = 0;
    s->bo = gbm_bo_create_with_modifiers2(pool->gbm, width, height, GBM_FORMAT_ARGB8888, &modifier, 1, GBM_BO_USE_RENDERING);
    if (!s->bo) return fail_kind(errno == ENOMEM ? 3 : 0, "cannot allocate linear ARGB8888 GPU buffer");
    if (gbm_bo_get_modifier(s->bo) != 0 || gbm_bo_get_plane_count(s->bo) != 1)
        return fail_kind(4, "GBM did not allocate single-plane linear storage");
    const uint32_t stride = gbm_bo_get_stride(s->bo);
    const uint32_t offset = gbm_bo_get_offset(s->bo, 0);
    if (stride > INT_MAX || offset > INT_MAX)
        return fail_kind(6, "GBM stride or offset exceeds EGLint representation");
    const uint64_t bytes = (uint64_t)stride * height;
    if (bytes > pool->budget - pool->stats.allocated_bytes) reclaim_idle(pool, s, idle);
    if (bytes > pool->budget - pool->stats.allocated_bytes) {
        int oversized = bytes > pool->budget;
        gbm_bo_destroy(s->bo); s->bo = NULL;
        if (oversized) { fail_kind(6, "one export frame's actual GBM stride exceeds the pool byte capacity"); return 4; }
        return 3;
    }
    // UINT64_MAX is the uncapped mode; the subtraction above also prevents overflow.
    s->bytes = bytes;
    pool->stats.allocated_bytes += bytes;
    s->fd = gbm_bo_get_fd(s->bo);
    if (s->fd < 0) return fail("cannot export GBM buffer FD");
    EGLint attributes[] = { EGL_WIDTH, (EGLint)width, EGL_HEIGHT, (EGLint)height,
        EGL_LINUX_DRM_FOURCC_EXT, GBM_FORMAT_ARGB8888, EGL_DMA_BUF_PLANE0_FD_EXT, s->fd,
        EGL_DMA_BUF_PLANE0_OFFSET_EXT, (EGLint)offset,
        EGL_DMA_BUF_PLANE0_PITCH_EXT, (EGLint)stride, EGL_NONE };
    s->image = eglCreateImageKHR(pool->display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attributes);
    if (s->image == EGL_NO_IMAGE_KHR) return fail("cannot import GBM buffer into producer EGL");
    glGenTextures(1, &s->texture); glBindTexture(GL_TEXTURE_2D, s->texture);
    glEGLImageTargetTexture2DOES(GL_TEXTURE_2D, s->image);
    glGenFramebuffers(1, &s->draw); glBindFramebuffer(GL_DRAW_FRAMEBUFFER, s->draw);
    glFramebufferTexture2D(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, s->texture, 0);
    if (glCheckFramebufferStatus(GL_DRAW_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) return fail("DMA-BUF framebuffer incomplete");
    s->width = width; s->height = height;
    pool->stats.allocations += 1;
    if (pool->stats.allocated_bytes > pool->stats.peak_bytes) pool->stats.peak_bytes = pool->stats.allocated_bytes;
    return gl_error();
}
void gizmo_dmabuf_pool_stats(struct export_pool *pool, struct export_stats *out) { *out = pool->stats; }
// Returns 3 for bounded storage pressure or producer work that has not completed.
int gizmo_dmabuf_pool_copy(struct export_pool *pool, uint32_t index, const uint8_t *idle, uint32_t source, uint32_t width, uint32_t height, struct gizmo_dmabuf *out) {
    memset(out, 0, sizeof *out); out->fd = out->fence = -1;
    error_text[0] = 0;
    if (pool->poisoned || index >= pool->count) return fail_kind(pool->poisoned ? 2 : 5, "invalid or poisoned export pool");
    if (!idle || !idle[index]) return fail_kind(8, "export slot still has active leases");
    if (!width || !height || width > INT_MAX || height > INT_MAX)
        return fail_kind(6, "export dimensions exceed GLsizei representation");
    if (width > (uint32_t)pool->max_texture || height > (uint32_t)pool->max_texture)
        return fail_kind(6, "export dimensions exceed GL_MAX_TEXTURE_SIZE");
    struct slot *s = &pool->slots[index];
    if (s->fence >= 0) {
        pool->stats.reuse_polls += 1;
        int ready = gizmo_dmabuf_poll(s->fence);
        if (!ready) return 3;
        if (ready < 0) return fail("cannot poll producer sync_file");
        close(s->fence); s->fence = -1;
    }
    LOAD(PFNGLGENFRAMEBUFFERSPROC, glGenFramebuffers);
    LOAD(PFNGLBINDFRAMEBUFFERPROC, glBindFramebuffer);
    LOAD(PFNGLFRAMEBUFFERTEXTURE2DPROC, glFramebufferTexture2D);
    LOAD(PFNGLCHECKFRAMEBUFFERSTATUSPROC, glCheckFramebufferStatus);
    LOAD(PFNGLBLITFRAMEBUFFERPROC, glBlitFramebuffer);
    LOAD(PFNGLDISABLEPROC, glDisable);
    LOAD(PFNGLENABLEPROC, glEnable);
    LOAD(PFNGLISENABLEDPROC, glIsEnabled);
    LOAD(PFNGLFLUSHPROC, glFlush);
    LOAD(PFNEGLCREATESYNCKHRPROC, eglCreateSyncKHR);
    LOAD(PFNEGLDESTROYSYNCKHRPROC, eglDestroySyncKHR);
    LOAD(PFNEGLDUPNATIVEFENCEFDANDROIDPROC, eglDupNativeFenceFDANDROID);
    int result = 0;
    if (s->width != width || s->height != height) {
        result = allocate_slot(pool, s, width, height, idle);
        if (result == 3 || result == 4) return result;
        if (result) goto failed;
    } else pool->stats.reuses += 1;
    if (!pool->read) glGenFramebuffers(1, &pool->read);
    glBindFramebuffer(GL_READ_FRAMEBUFFER, pool->read);
    glFramebufferTexture2D(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, source, 0);
    glBindFramebuffer(GL_DRAW_FRAMEBUFFER, s->draw);
    if (glCheckFramebufferStatus(GL_READ_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) { result = fail("source framebuffer incomplete"); goto failed; }
    GLboolean srgb = glIsEnabled(GL_FRAMEBUFFER_SRGB);
    glDisable(GL_FRAMEBUFFER_SRGB);
    // Preserve encoded sRGB bytes, as upstream does, and flip to top-left rows.
    glBlitFramebuffer(0, 0, width, height, 0, height, width, 0, GL_COLOR_BUFFER_BIT, GL_NEAREST);
    if (srgb) glEnable(GL_FRAMEBUFFER_SRGB);
    EGLSyncKHR fence = eglCreateSyncKHR(pool->display, EGL_SYNC_NATIVE_FENCE_ANDROID, NULL);
    glFlush();
    if (fence == EGL_NO_SYNC_KHR) { result = fail("cannot create producer native fence"); goto failed; }
    s->fence = eglDupNativeFenceFDANDROID(pool->display, fence);
    eglDestroySyncKHR(pool->display, fence);
    if (s->fence < 0) { result = fail("cannot export producer sync_file"); goto failed; }
    out->fd = fcntl(s->fd, F_DUPFD_CLOEXEC, 0);
    out->fence = fcntl(s->fence, F_DUPFD_CLOEXEC, 0);
    if (out->fd < 0 || out->fence < 0) { result = fail("cannot duplicate export descriptors"); goto failed; }
    result = gl_error();
    if (result) goto failed;
    out->width = width; out->height = height; out->stride = gbm_bo_get_stride(s->bo);
    out->offset = gbm_bo_get_offset(s->bo, 0); out->fourcc = GBM_FORMAT_ARGB8888; out->modifier = 0;
    pool->stats.submissions += 1;
    return 0;
failed:
    if (out->fd >= 0) close(out->fd);
    if (out->fence >= 0) close(out->fence);
    out->fd = out->fence = -1;
    // A failed submission never makes this storage eligible for further writes.
    pool->poisoned = 1;
    int error = gl_error();
    return error == 2 ? 2 : result;
}
