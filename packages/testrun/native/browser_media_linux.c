// Optional system GStreamer adapter. No encoder process, shell or ambient PATH.
// Headers are build inputs; versioned shared objects are loaded only on demand.
#include <gst/gst.h>
#include <gst/app/gstappsrc.h>
#include <gst/app/gstappsink.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdlib.h>
#include <stdio.h>

#define API(X) \
    X(gst_init_check) X(gst_element_factory_find) X(gst_object_unref) \
    X(gst_parse_launch) X(gst_bin_get_by_name) X(gst_element_set_state) \
    X(gst_caps_from_string) X(gst_caps_unref) X(gst_buffer_new_allocate) \
    X(gst_buffer_fill) X(gst_buffer_unref) X(gst_element_get_bus) \
    X(gst_bus_timed_pop_filtered) X(gst_bus_pop_filtered) X(gst_message_unref) X(gst_sample_unref) \
    X(gst_sample_get_buffer) X(gst_sample_get_caps) X(gst_caps_get_structure) \
    X(gst_structure_get_int) X(gst_app_src_push_buffer) \
    X(gst_app_src_end_of_stream) X(gst_app_sink_try_pull_sample) \
    X(gst_app_sink_is_eos) X(g_object_set) X(g_object_get) X(g_error_free) \
    X(gst_util_get_timestamp)
#define DECLARE(name) static __typeof__(&name) p_##name;
API(DECLARE)
static pthread_once_t once = PTHREAD_ONCE_INIT;
static int loaded;

static void load(void) {
    void *core = dlopen("libgstreamer-1.0.so.0", RTLD_NOW | RTLD_LOCAL);
    void *app = dlopen("libgstapp-1.0.so.0", RTLD_NOW | RTLD_LOCAL);
    if (!core || !app) {
        if (app) dlclose(app);
        if (core) dlclose(core);
        return;
    }
    // Keep both libraries resident: plugin instances and GTypes survive calls.
#define LOAD(name) \
    p_##name = dlsym(app, #name); \
    if (!p_##name) p_##name = dlsym(core, #name); \
    if (!p_##name) return;
    API(LOAD)
    loaded = p_gst_init_check(NULL, NULL, NULL);
}

int sb_browser_gst_available(void) {
    pthread_once(&once, load);
    if (!loaded) return 0;
    const char *plugins[] = {"appsrc", "appsink", "x264enc", "h264parse",
                             "mp4mux", "qtdemux", "avdec_h264", "filesrc", "filesink"};
    for (size_t i = 0; i < sizeof(plugins) / sizeof(*plugins); i++) {
        GstElementFactory *factory = p_gst_element_factory_find(plugins[i]);
        if (!factory) return 0;
        p_gst_object_unref(factory);
    }
    return 1;
}

typedef struct {
    GstElement *pipeline;
    GstElement *source;
    GstBuffer *pending;
    guint64 last_pts;
    size_t width, rows, stride, buffer_size;
} Writer;

void sb_browser_gst_close(void *handle) {
    Writer *w = handle;
    if (!w) return;
    if (w->pending) p_gst_buffer_unref(w->pending);
    if (w->pipeline) p_gst_element_set_state(w->pipeline, GST_STATE_NULL);
    if (w->source) p_gst_object_unref(w->source);
    if (w->pipeline) p_gst_object_unref(w->pipeline);
    free(w);
}

static GstElement *pipeline(const char *description, const char *path) {
    GError *error = NULL;
    GstElement *pipe = p_gst_parse_launch(description, &error);
    if (error) {
        p_g_error_free(error);
        if (pipe) p_gst_object_unref(pipe);
        return NULL;
    }
    if (!pipe) return NULL;
    GstElement *file = p_gst_bin_get_by_name((GstBin *)pipe, "file");
    if (!file) { p_gst_object_unref(pipe); return NULL; }
    // The path is a property, never interpolated into pipeline syntax.
    p_g_object_set(file, "location", path, NULL);
    p_gst_object_unref(file);
    return pipe;
}

void *sb_browser_gst_open(const char *path, unsigned width, unsigned height) {
    if (!sb_browser_gst_available() || !width || !height || width % 2 || height % 2 ||
        (guint64)width * height > 8000000) return NULL;
    Writer *w = calloc(1, sizeof(*w));
    if (!w) return NULL;
    // Tightly packed NV12 input is width x rows; GStreamer's default raw-video
    // layout aligns each output row to four bytes.
    w->width = width;
    w->rows = (size_t)height * 3 / 2;
    w->stride = (width + 3u) & ~3u;
    w->buffer_size = w->stride * w->rows;
    w->pipeline = pipeline("appsrc name=source format=time block=false ! "
        "x264enc speed-preset=ultrafast tune=zerolatency bframes=0 ! "
        "h264parse ! mp4mux trak-timescale=1000000 ! filesink name=file", path);
    if (!w->pipeline) goto fail;
    w->source = p_gst_bin_get_by_name((GstBin *)w->pipeline, "source");
    if (!w->source) goto fail;
    char caps_text[160];
    snprintf(caps_text, sizeof(caps_text),
             "video/x-raw,format=NV12,width=%u,height=%u,framerate=0/1", width, height);
    GstCaps *caps = p_gst_caps_from_string(caps_text);
    if (!caps) goto fail;
    p_g_object_set(w->source, "caps", caps, "max-bytes", (guint64)w->buffer_size * 2, NULL);
    p_gst_caps_unref(caps);
    if (p_gst_element_set_state(w->pipeline, GST_STATE_PLAYING) == GST_STATE_CHANGE_FAILURE)
        goto fail;
    return w;
fail:
    sb_browser_gst_close(w);
    return NULL;
}

int sb_browser_gst_append(void *handle, const unsigned char *bytes, size_t length, guint64 pts) {
    Writer *w = handle;
    if (!w || length != w->width * w->rows || (w->pending && pts <= w->last_pts)) return -1;
    // The MP4 track has microsecond ticks. Decline intervals it cannot retain
    // rather than admitting duplicate decoded timestamps or zero durations.
    if (w->pending && pts - w->last_pts < GST_USECOND) return 1;
    // A stopped streaming task must fail promptly rather than look like a
    // permanently full back-pressure queue for the remaining capture duration.
    GstBus *bus = p_gst_element_get_bus(w->pipeline);
    GstMessage *error = p_gst_bus_pop_filtered(bus, GST_MESSAGE_ERROR);
    p_gst_object_unref(bus);
    if (error) { p_gst_message_unref(error); return -1; }
    guint64 queued = 0;
    p_g_object_get(w->source, "current-level-bytes", &queued, NULL);
    if (queued >= w->buffer_size * 2) return 1;
    GstBuffer *buffer = p_gst_buffer_new_allocate(NULL, w->buffer_size, NULL);
    if (!buffer) return -1;
    for (size_t row = 0; row < w->rows; row++) {
        if (p_gst_buffer_fill(buffer, row * w->stride, bytes + row * w->width, w->width) != w->width) {
            p_gst_buffer_unref(buffer); return -1;
        }
    }
    GST_BUFFER_PTS(buffer) = pts;
    GST_BUFFER_DTS(buffer) = pts;
    if (w->pending) {
        GST_BUFFER_DURATION(w->pending) = pts - w->last_pts;
        GstBuffer *previous = w->pending;
        w->pending = NULL;
        if (p_gst_app_src_push_buffer((GstAppSrc *)w->source, previous) != GST_FLOW_OK) {
            p_gst_buffer_unref(buffer); return -1;
        }
    }
    w->pending = buffer;
    w->last_pts = pts;
    return 0;
}

static int wait_for_eos(GstElement *pipe, GstClockTime timeout) {
    GstBus *bus = p_gst_element_get_bus(pipe);
    GstMessage *message = p_gst_bus_timed_pop_filtered(bus, timeout,
                                                     GST_MESSAGE_EOS | GST_MESSAGE_ERROR);
    int ok = message && GST_MESSAGE_TYPE(message) == GST_MESSAGE_EOS;
    if (message) p_gst_message_unref(message);
    p_gst_object_unref(bus);
    return ok;
}

int sb_browser_gst_finish(void *handle, guint64 end) {
    Writer *w = handle;
    if (!w || !w->pending || end <= w->last_pts) return -1;
    GST_BUFFER_DURATION(w->pending) = end - w->last_pts;
    GstBuffer *last = w->pending;
    w->pending = NULL;
    if (p_gst_app_src_push_buffer((GstAppSrc *)w->source, last) != GST_FLOW_OK ||
        p_gst_app_src_end_of_stream((GstAppSrc *)w->source) != GST_FLOW_OK) return -1;
    return wait_for_eos(w->pipeline, 30 * GST_SECOND) ? 0 : -1;
}

int sb_browser_gst_verify(const char *path, unsigned width, unsigned height,
                          guint64 expected, guint64 *frames, guint64 *last_pts,
                          guint64 *end) {
    if (!sb_browser_gst_available()) return -1;
    GstElement *pipe = pipeline("filesrc name=file ! qtdemux ! h264parse ! "
        "avdec_h264 output-corrupt=false ! video/x-raw ! appsink name=sink sync=false max-buffers=1", path);
    if (!pipe) return -1;
    GstElement *sink = p_gst_bin_get_by_name((GstBin *)pipe, "sink");
    int ok = 0;
    *frames = 0;
    *last_pts = 0;
    *end = 0;
    if (!sink || p_gst_element_set_state(pipe, GST_STATE_PLAYING) == GST_STATE_CHANGE_FAILURE)
        goto done;
    // Every sample gets a bounded wait, and total sample count is bounded by
    // the admitted writer frames. A stalled/corrupt track cannot publish.
    guint64 seconds = expected / 30 + 1;
    if (seconds < 60) seconds = 60;
    if (seconds > 600) seconds = 600;
    guint64 deadline = p_gst_util_get_timestamp() + seconds * GST_SECOND;
    while (*frames <= expected) {
        guint64 now = p_gst_util_get_timestamp();
        if (now >= deadline) break;
        guint64 remaining = deadline - now;
        GstSample *sample = p_gst_app_sink_try_pull_sample((GstAppSink *)sink,
            remaining < 5 * GST_SECOND ? remaining : 5 * GST_SECOND);
        if (!sample) {
            ok = p_gst_app_sink_is_eos((GstAppSink *)sink) && *frames == expected && expected > 0;
            break;
        }
        GstBuffer *buffer = p_gst_sample_get_buffer(sample);
        GstCaps *caps = p_gst_sample_get_caps(sample);
        int actual_width = 0, actual_height = 0;
        GstStructure *structure = caps ? p_gst_caps_get_structure(caps, 0) : NULL;
        int valid = buffer && structure &&
            p_gst_structure_get_int(structure, "width", &actual_width) &&
            p_gst_structure_get_int(structure, "height", &actual_height) &&
            actual_width == (int)width && actual_height == (int)height &&
            GST_BUFFER_PTS_IS_VALID(buffer) && GST_BUFFER_DURATION_IS_VALID(buffer) &&
            GST_BUFFER_DURATION(buffer) <= G_MAXUINT64 - GST_BUFFER_PTS(buffer) &&
            (*frames == 0 || GST_BUFFER_PTS(buffer) > *last_pts);
        if (valid) {
            *last_pts = GST_BUFFER_PTS(buffer);
            *end = *last_pts + GST_BUFFER_DURATION(buffer);
            ++*frames;
        }
        p_gst_sample_unref(sample);
        if (!valid) break;
    }
    if (ok) ok = wait_for_eos(pipe, GST_SECOND);
done:
    p_gst_element_set_state(pipe, GST_STATE_NULL);
    if (sink) p_gst_object_unref(sink);
    p_gst_object_unref(pipe);
    return ok ? 0 : -1;
}
