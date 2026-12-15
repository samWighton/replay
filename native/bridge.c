#include <mxl/mxl.h>
#include <mxl/flow.h>
#include <mxl/time.h>
#include <string.h>

// Each process owns exactly one flow endpoint on its media thread.
static mxlInstance instance;
static mxlFlowWriter writer;
static mxlFlowReader reader;
static const mxlRational rate = {50, 1};

int connect_flow(const char *domain, const char *flow, bool publish) {
    instance = mxlCreateInstance(domain, "{}");
    if (!instance) return -1;
    if (publish)
        return mxlCreateFlowWriter(instance, flow, NULL, &writer, NULL, NULL);
    return mxlCreateFlowReader(instance, flow, NULL, &reader);
}

void disconnect_flow(void) {
    if (writer) mxlReleaseFlowWriter(instance, writer);
    if (reader) mxlReleaseFlowReader(instance, reader);
    mxlDestroyInstance(instance);
    writer = NULL;
    reader = NULL;
}

uint64_t current_index(void) { return mxlGetCurrentIndex(&rate); }

int publish_frame(uint64_t index, const uint8_t *bytes, size_t len) {
    mxlGrainInfo g = {.size = sizeof(g)};
    uint8_t *p;
    int rc = mxlFlowWriterOpenGrain(writer, index, &g, &p);
    if (rc) return rc;
    if (len != g.grainSize) {
        mxlFlowWriterCancelGrain(writer);
        return -1;
    }
    memcpy(p, bytes, len);
    g.validSlices = g.totalSlices;
    return mxlFlowWriterCommitGrain(writer, &g);
}

// A monitor samples the head; recorders require an exact, contiguous index.
int receive_frame(uint64_t index, uint8_t *bytes, size_t len) {
    if (index == UINT64_MAX) {
        mxlFlowRuntimeInfo info;
        int rc = mxlFlowReaderGetRuntimeInfo(reader, &info);
        if (rc) return rc;
        index = info.headIndex;
        if (index == MXL_UNDEFINED_INDEX) return -1;
    }
    mxlGrainInfo g = {.size = sizeof(g)};
    uint8_t *p;
    int rc = mxlFlowReaderGetGrain(reader, index, 100000000, &g, &p);
    if (rc == MXL_ERR_TIMEOUT || rc == MXL_ERR_OUT_OF_RANGE_TOO_EARLY) return -1;
    if (rc) return rc;
    if (g.index != index || len != g.grainSize) return -2;
    memcpy(bytes, p, len);
    // Reject a ring slot recycled during the copy.
    return mxlFlowReaderGetGrainNonBlocking(reader, index, &g, &p);
}
