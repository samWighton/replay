#include <mxl/flow.h>
#include <mxl/time.h>
#include <string.h>

typedef struct {
    mxlInstance instance;
    mxlFlowWriter writer;
    mxlFlowReader reader;
    uint64_t history;
} Endpoint;

int replay_open(Endpoint *ep, const char *domain, const char *flow, bool publish, bool small) {
    ep->instance = mxlCreateInstance(domain, "{}");
    if (!ep->instance) return -1;
    mxlFlowConfigInfo config = {0};
    mxlStatus rc;
    if (publish) {
        rc = mxlCreateFlowWriter(ep->instance, flow, NULL, &ep->writer, &config, NULL);
    } else {
        rc = mxlCreateFlowReader(ep->instance, flow, NULL, &ep->reader);
        if (!rc) rc = mxlFlowReaderGetConfigInfo(ep->reader, &config);
    }
    if (rc) return rc;
    // Packed v210 has one plane. All remaining plane strides must be zero.
    const uint32_t strides[MXL_MAX_PLANES_PER_GRAIN] = {small ? 896 : 5120};
    if (config.common.format != MXL_DATA_FORMAT_VIDEO ||
        config.common.payloadLocation != MXL_PAYLOAD_LOCATION_HOST_MEMORY ||
        config.common.grainRate.numerator != 50 || config.common.grainRate.denominator != 1 ||
        memcmp(config.discrete.sliceSizes, strides, sizeof(strides)) != 0 ||
        config.discrete.grainCount < 2 || (publish && config.discrete.grainCount > 17)) return -2;
    ep->history = config.discrete.grainCount;
    return 0;
}

void replay_close(Endpoint *ep) {
    if (ep->writer) mxlReleaseFlowWriter(ep->instance, ep->writer);
    if (ep->reader) mxlReleaseFlowReader(ep->instance, ep->reader);
    if (ep->instance) mxlDestroyInstance(ep->instance);
}

static bool layout(const mxlGrainInfo *g, size_t len) {
    return g->grainSize == len && ((len == 5120 * 1080 && g->totalSlices == 1080) ||
                                  (len == 896 * 180 && g->totalSlices == 180));
}

// Fresh, single-producer rehearsal Flows only. The pinned POSIX SDK
// initializes every discrete header with index 0 and no valid slices.
// Inspect the entire ring before opening any slot: cancellation does
// not restore the header that open replaced.
int replay_prefault_fresh(Endpoint *ep) {
    const size_t len = 5120 * 1080;
    for (uint64_t i = 0; i < ep->history; ++i) {
        mxlGrainInfo g = {.size = sizeof(g)};
        int rc = mxlFlowWriterGetGrainInfo(ep->writer, i, &g);
        if (rc) return rc;
        if (g.size != sizeof(g) || !layout(&g, len)) return -8;
        if (g.index || g.validSlices || g.flags) return -11;
    }
    for (uint64_t i = 0; i < ep->history; ++i) {
        mxlGrainInfo g = {.size = sizeof(g)};
        uint8_t *payload = NULL;
        const uint64_t index = ep->history + i;
        int rc = mxlFlowWriterOpenGrain(ep->writer, index, &g, &payload);
        if (rc) return rc;
        if (!payload || g.index != index || g.validSlices || !layout(&g, len)) {
            rc = -8;
        } else {
            // Include the last partial page when the header offsets the payload.
            for (size_t pos = 0; pos < len; pos += 4096) payload[pos] = 0;
            payload[len - 1] = 0;
        }
        int cancel = mxlFlowWriterCancelGrain(ep->writer);
        if (cancel) return cancel;
        if (rc) return rc;
    }
    return 0;
}

typedef struct {
    const uint8_t *bytes;
    size_t len;
} Part;

static int publish(Endpoint *ep, uint64_t index, const Part *parts, size_t count, size_t len) {
    mxlGrainInfo g = {.size = sizeof(g)};
    uint8_t *payload = NULL;
    int rc = mxlFlowWriterOpenGrain(ep->writer, index, &g, &payload);
    if (rc) return rc;
    if (!payload || g.index != index || !layout(&g, len)) {
        rc = -3;
    } else {
        for (size_t i = 0; i < count; ++i) {
            memcpy(payload, parts[i].bytes, parts[i].len);
            payload += parts[i].len;
        }
        g.flags = 0;
        g.validSlices = g.totalSlices;
        rc = mxlFlowWriterCommitGrain(ep->writer, &g);
    }
    if (rc) mxlFlowWriterCancelGrain(ep->writer);
    return rc;
}

// Single producer. Opening reserves one history slot immediately.
// Leave validSlices at zero and the Flow head unchanged until commit.
int replay_prepare(Endpoint *ep, uint64_t index, const uint8_t *bytes, size_t len) {
    mxlGrainInfo g = {.size = sizeof(g)};
    uint8_t *payload = NULL;
    int rc = mxlFlowWriterOpenGrain(ep->writer, index, &g, &payload);
    if (rc) return rc;
    if (!payload || g.size != sizeof(g) || g.index != index || g.validSlices ||
        g.flags || !layout(&g, len)) {
        mxlFlowWriterCancelGrain(ep->writer);
        return -8;
    }
    memcpy(payload, bytes, len);
    return 0;
}

int replay_commit(Endpoint *ep, uint64_t index) {
    mxlGrainInfo g = {.size = sizeof(g)};
    int rc = mxlFlowWriterGetGrainInfo(ep->writer, index, &g);
    if (rc) return rc;
    if (g.size != sizeof(g) || g.index != index || g.validSlices ||
        g.flags || !layout(&g, 5120 * 1080)) return -8;
    g.validSlices = g.totalSlices;
    return mxlFlowWriterCommitGrain(ep->writer, &g);
}

void replay_cancel(Endpoint *ep) {
    mxlFlowWriterCancelGrain(ep->writer);
}

int replay_publish(Endpoint *ep, uint64_t index, const uint8_t *bytes, size_t len) {
    const Part part = {bytes, len};
    return publish(ep, index, &part, 1, len);
}

int replay_publish_bands(Endpoint *ep, uint64_t index, const Part *parts, size_t count) {
    const size_t bytes = 5120 * 1080;
    size_t remaining = bytes;
    if (!parts || count > 128) return -3;
    for (size_t i = 0; i < count; ++i) {
        if (!parts[i].bytes || !parts[i].len || parts[i].len % 5120 ||
            parts[i].len > remaining) return -3;
        remaining -= parts[i].len;
    }
    if (remaining) return -3;
    return publish(ep, index, parts, count, bytes);
}

// The SDK returns nonnegative status codes. Keep the first failed
// precondition distinct from a failed second check after copying.
static int validate(const mxlGrainInfo *g, uint64_t index, size_t len, const uint8_t *payload) {
    if (!payload || g->size != sizeof(*g) || !layout(g, len)) return -8;
    if (g->index != index) return -7;
    if (g->flags & MXL_GRAIN_FLAG_INVALID) return -3;
    if (g->validSlices != g->totalSlices) return -9;
    return 0;
}

static int inspect(Endpoint *ep, uint64_t index, uint8_t *bytes, const uint8_t *expected,
                   size_t len, uint64_t timeout_ns) {
    // An empty ring has head UINT64_MAX, so the SDK treats every request as old.
    mxlFlowRuntimeInfo runtime;
    int rc = mxlFlowReaderGetRuntimeInfo(ep->reader, &runtime);
    if (rc) return rc;
    if (runtime.headIndex == MXL_UNDEFINED_INDEX) return -4;

    mxlGrainInfo g = {.size = sizeof(g)};
    uint8_t *payload = NULL;
    rc = timeout_ns ? mxlFlowReaderGetGrain(ep->reader, index, timeout_ns, &g, &payload)
                    : mxlFlowReaderGetGrainNonBlocking(ep->reader, index, &g, &payload);
    if (rc == MXL_ERR_OUT_OF_RANGE_TOO_EARLY || rc == MXL_ERR_TIMEOUT) return -5;
    if (rc == MXL_ERR_OUT_OF_RANGE_TOO_LATE) return -6;
    if (rc) return rc;
    rc = validate(&g, index, len, payload);
    if (rc) return rc;
    int mismatch = 0;
    if (expected) mismatch = memcmp(payload, expected, len);
    else memcpy(bytes, payload, len);
    // A producer can recycle the slot during either operation. Reject
    // the observation even if all of the bytes happened to match.
    rc = mxlFlowReaderGetGrainNonBlocking(ep->reader, index, &g, &payload);
    if (rc == MXL_ERR_OUT_OF_RANGE_TOO_LATE || rc == MXL_ERR_OUT_OF_RANGE_TOO_EARLY) return -10;
    if (rc) return rc;
    if (validate(&g, index, len, payload)) return -10;
    return mismatch ? -12 : 0;
}

int replay_read(Endpoint *ep, uint64_t index, uint8_t *bytes, size_t len, uint64_t timeout_ns) {
    return inspect(ep, index, bytes, NULL, len, timeout_ns);
}

int replay_compare(Endpoint *ep, uint64_t index, const uint8_t *expected, size_t len) {
    return inspect(ep, index, NULL, expected, len, 0);
}
