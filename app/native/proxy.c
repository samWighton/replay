// Fixed-format proxy only. Keep libjpeg fatal errors and non-local jumps
// inside C. Never call exit(), resize the Rust buffer or retain a pointer.
#include <setjmp.h>
#include <stddef.h>
#include <stdio.h>
#include <jpeglib.h>

_Static_assert(BITS_IN_JSAMPLE == 8, "expected 8-bit libjpeg");

struct failure {
    struct jpeg_error_mgr base;
    jmp_buf target;
};

static void fail(j_common_ptr jpeg) {
    struct failure *error = (struct failure *)jpeg->err;
    longjmp(error->target, 1);
}

static boolean full(j_compress_ptr jpeg) {
    fail((j_common_ptr)jpeg);
    return FALSE;
}

static void noop(j_compress_ptr jpeg) { (void)jpeg; }

// The compressor lives in the caller so it remains valid for cleanup
// after longjmp, even if the error occurs during initialization.
static size_t encode(struct jpeg_compress_struct *jpeg, const unsigned char *rgb,
                     unsigned char *out, size_t capacity) {
    struct failure error;
    struct jpeg_destination_mgr dest = {out, capacity, noop, full, noop};
    jpeg->err = jpeg_std_error(&error.base);
    error.base.error_exit = fail;
    if (setjmp(error.target)) {
        jpeg_destroy_compress(jpeg);
        return 0;
    }
    jpeg_create_compress(jpeg);
    jpeg->dest = &dest;
    jpeg->image_width = 320;
    jpeg->image_height = 180;
    jpeg->input_components = 3;
    jpeg->in_color_space = JCS_RGB;
    jpeg_set_defaults(jpeg);
    jpeg->comp_info[0].h_samp_factor = 1;
    jpeg->comp_info[0].v_samp_factor = 1;
    jpeg_set_quality(jpeg, 78, TRUE);
    jpeg_start_compress(jpeg, TRUE);
    while (jpeg->next_scanline < jpeg->image_height) {
        JSAMPROW row = (JSAMPROW)(rgb + jpeg->next_scanline * 320 * 3);
        if (jpeg_write_scanlines(jpeg, &row, 1) != 1)
            fail((j_common_ptr)jpeg);
    }
    jpeg_finish_compress(jpeg);
    jpeg_destroy_compress(jpeg);
    return capacity - dest.free_in_buffer;
}

size_t replay_proxy_jpeg(const unsigned char *rgb, size_t len,
                         unsigned char *out, size_t capacity) {
    if (len != 320 * 180 * 3 || !capacity) return 0;
    struct jpeg_compress_struct jpeg = {0};
    return encode(&jpeg, rgb, out, capacity);
}
