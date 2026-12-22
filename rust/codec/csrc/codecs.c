/*
 * Squeeze native codec bridge.
 *
 * Thin C shims around the system libavif and libjxl APIs. JPEG, WebP and PNG
 * live in pure/bundled Rust crates; these two codecs are linked from Homebrew
 * (see README) because their native libraries are large C/C++ projects.
 */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>

#include <avif/avif.h>
#include <jxl/color_encoding.h>
#include <jxl/decode.h>
#include <jxl/encode.h>
#include <jxl/thread_parallel_runner.h>

static void set_err(char *err, size_t err_len, const char *msg) {
    if (err && err_len) {
        snprintf(err, err_len, "%s", msg ? msg : "codec error");
    }
}

void sq_free(void *ptr) {
    free(ptr);
}

/* ───────────────────────────── AVIF ───────────────────────────── */

int sq_avif_encode(const uint8_t *rgba, int width, int height, int quality, int speed,
                   int subsample, int lossless, uint8_t **out_data, size_t *out_len,
                   char *err, size_t err_len) {
    if (!rgba || width <= 0 || height <= 0 || !out_data || !out_len) {
        set_err(err, err_len, "invalid AVIF encode arguments");
        return 0;
    }
    *out_data = NULL;
    *out_len = 0;

    avifPixelFormat format = AVIF_PIXEL_FORMAT_YUV444;
    if (!lossless) {
        if (subsample == 0) format = AVIF_PIXEL_FORMAT_YUV420;
        else if (subsample == 1) format = AVIF_PIXEL_FORMAT_YUV422;
        else format = AVIF_PIXEL_FORMAT_YUV444;
    }

    avifImage *image = avifImageCreate(width, height, 8, format);
    if (!image) {
        set_err(err, err_len, "could not allocate AVIF image");
        return 0;
    }
    image->colorPrimaries = AVIF_COLOR_PRIMARIES_BT709;
    image->transferCharacteristics = AVIF_TRANSFER_CHARACTERISTICS_SRGB;
    image->matrixCoefficients = AVIF_MATRIX_COEFFICIENTS_BT601;
    image->yuvRange = AVIF_RANGE_FULL;
    image->alphaPremultiplied = AVIF_FALSE;

    avifRGBImage rgb;
    avifRGBImageSetDefaults(&rgb, image);
    rgb.format = AVIF_RGB_FORMAT_RGBA;
    rgb.depth = 8;
    rgb.width = width;
    rgb.height = height;
    rgb.ignoreAlpha = 0;
    avifResult r = avifRGBImageAllocatePixels(&rgb);
    if (r != AVIF_RESULT_OK) {
        set_err(err, err_len, avifResultToString(r));
        avifImageDestroy(image);
        return 0;
    }
    size_t row_bytes = (size_t)width * 4;
    for (int y = 0; y < height; y++) {
        memcpy(rgb.pixels + (size_t)y * rgb.rowBytes, rgba + (size_t)y * row_bytes, row_bytes);
    }
    r = avifImageRGBToYUV(image, &rgb);
    avifRGBImageFreePixels(&rgb);
    if (r != AVIF_RESULT_OK) {
        set_err(err, err_len, avifResultToString(r));
        avifImageDestroy(image);
        return 0;
    }

    avifEncoder *encoder = avifEncoderCreate();
    if (!encoder) {
        set_err(err, err_len, "could not allocate AVIF encoder");
        avifImageDestroy(image);
        return 0;
    }
    int q = quality < 1 ? 1 : (quality > 100 ? 100 : quality);
    encoder->quality = lossless ? AVIF_QUALITY_LOSSLESS : q;
    encoder->qualityAlpha = AVIF_QUALITY_LOSSLESS; /* keep transparency lossless in lossy mode too */
    encoder->speed = speed < 0 ? 0 : (speed > 10 ? 10 : speed);
    encoder->maxThreads = 4;
    encoder->timescale = 1;

    avifRWData output = AVIF_DATA_EMPTY;
    r = avifEncoderAddImage(encoder, image, 1, AVIF_ADD_IMAGE_FLAG_SINGLE);
    if (r == AVIF_RESULT_OK) {
        r = avifEncoderFinish(encoder, &output);
    }
    avifEncoderDestroy(encoder);
    avifImageDestroy(image);
    if (r != AVIF_RESULT_OK) {
        set_err(err, err_len, avifResultToString(r));
        avifRWDataFree(&output);
        return 0;
    }
    uint8_t *buf = (uint8_t *)malloc(output.size);
    if (!buf) {
        set_err(err, err_len, "out of memory copying AVIF output");
        avifRWDataFree(&output);
        return 0;
    }
    memcpy(buf, output.data, output.size);
    *out_data = buf;
    *out_len = output.size;
    avifRWDataFree(&output);
    return 1;
}

int sq_avif_decode(const uint8_t *data, size_t len, uint8_t **out_rgba, int *out_w, int *out_h,
                   char *err, size_t err_len) {
    if (!data || len == 0 || !out_rgba || !out_w || !out_h) {
        set_err(err, err_len, "invalid AVIF decode arguments");
        return 0;
    }
    *out_rgba = NULL;
    *out_w = 0;
    *out_h = 0;

    avifDecoder *decoder = avifDecoderCreate();
    if (!decoder) {
        set_err(err, err_len, "could not allocate AVIF decoder");
        return 0;
    }
    decoder->maxThreads = 4;
    decoder->ignoreExif = AVIF_TRUE;
    decoder->ignoreXMP = AVIF_TRUE;

    avifResult r = avifDecoderSetIOMemory(decoder, data, len);
    if (r == AVIF_RESULT_OK) r = avifDecoderParse(decoder);
    if (r == AVIF_RESULT_OK) r = avifDecoderNextImage(decoder);
    if (r != AVIF_RESULT_OK) {
        set_err(err, err_len, avifResultToString(r));
        avifDecoderDestroy(decoder);
        return 0;
    }

    avifRGBImage rgb;
    avifRGBImageSetDefaults(&rgb, decoder->image);
    rgb.format = AVIF_RGB_FORMAT_RGBA;
    rgb.depth = 8;
    rgb.ignoreAlpha = 0;
    r = avifRGBImageAllocatePixels(&rgb);
    if (r == AVIF_RESULT_OK) r = avifImageYUVToRGB(decoder->image, &rgb);
    if (r != AVIF_RESULT_OK) {
        set_err(err, err_len, avifResultToString(r));
        avifRGBImageFreePixels(&rgb);
        avifDecoderDestroy(decoder);
        return 0;
    }

    int w = (int)decoder->image->width;
    int h = (int)decoder->image->height;
    size_t stride = (size_t)w * 4;
    uint8_t *pixels = (uint8_t *)malloc(stride * (size_t)h);
    if (!pixels) {
        set_err(err, err_len, "out of memory copying AVIF pixels");
        avifRGBImageFreePixels(&rgb);
        avifDecoderDestroy(decoder);
        return 0;
    }
    for (int y = 0; y < h; y++) {
        memcpy(pixels + (size_t)y * stride, rgb.pixels + (size_t)y * rgb.rowBytes, stride);
    }
    avifRGBImageFreePixels(&rgb);
    avifDecoderDestroy(decoder);
    *out_rgba = pixels;
    *out_w = w;
    *out_h = h;
    return 1;
}

/* ───────────────────────────── JPEG XL ───────────────────────────── */

int sq_jxl_encode(const uint8_t *rgba, int width, int height, int has_alpha, int lossless,
                  float quality, int effort, int progressive, uint8_t **out_data, size_t *out_len,
                  char *err, size_t err_len) {
    if (!rgba || width <= 0 || height <= 0 || !out_data || !out_len) {
        set_err(err, err_len, "invalid JPEG XL encode arguments");
        return 0;
    }
    *out_data = NULL;
    *out_len = 0;

    JxlEncoder *enc = JxlEncoderCreate(NULL);
    if (!enc) {
        set_err(err, err_len, "could not allocate JPEG XL encoder");
        return 0;
    }
    JxlEncoderFrameSettings *fs = JxlEncoderFrameSettingsCreate(enc, NULL);
    if (!fs) {
        set_err(err, err_len, "could not create JPEG XL frame settings");
        JxlEncoderDestroy(enc);
        return 0;
    }

    int eff = effort < 1 ? 1 : (effort > 10 ? 10 : effort);
    if (JxlEncoderFrameSettingsSetOption(fs, JXL_ENC_FRAME_SETTING_EFFORT, eff) != JXL_ENC_SUCCESS) {
        set_err(err, err_len, "invalid JPEG XL effort");
        JxlEncoderDestroy(enc);
        return 0;
    }
    if (progressive && !lossless) {
        JxlEncoderFrameSettingsSetOption(fs, JXL_ENC_FRAME_SETTING_PROGRESSIVE_AC, 1);
        JxlEncoderFrameSettingsSetOption(fs, JXL_ENC_FRAME_SETTING_PROGRESSIVE_DC, 1);
        JxlEncoderFrameSettingsSetOption(fs, JXL_ENC_FRAME_SETTING_GROUP_ORDER, 1);
        JxlEncoderFrameSettingsSetOption(fs, JXL_ENC_FRAME_SETTING_RESPONSIVE, 1);
        JxlEncoderFrameSettingsSetOption(fs, JXL_ENC_FRAME_SETTING_PATCHES, 0);
    }
    if (lossless) {
        if (JxlEncoderSetFrameLossless(fs, JXL_TRUE) != JXL_ENC_SUCCESS) {
            set_err(err, err_len, "could not enable JPEG XL lossless mode");
            JxlEncoderDestroy(enc);
            return 0;
        }
    } else {
        float q = quality < 1.0f ? 1.0f : (quality > 100.0f ? 100.0f : quality);
        float distance = JxlEncoderDistanceFromQuality(q);
        if (JxlEncoderSetFrameDistance(fs, distance) != JXL_ENC_SUCCESS) {
            set_err(err, err_len, "could not set JPEG XL quality");
            JxlEncoderDestroy(enc);
            return 0;
        }
    }

    JxlBasicInfo info;
    JxlEncoderInitBasicInfo(&info);
    info.xsize = (uint32_t)width;
    info.ysize = (uint32_t)height;
    info.bits_per_sample = 8;
    info.exponent_bits_per_sample = 0;
    info.num_color_channels = 3;
    if (has_alpha) {
        info.num_extra_channels = 1;
        info.alpha_bits = 8;
        info.alpha_exponent_bits = 0;
    }
    info.uses_original_profile = lossless ? JXL_TRUE : JXL_FALSE;
    if (JxlEncoderSetBasicInfo(enc, &info) != JXL_ENC_SUCCESS) {
        set_err(err, err_len, "could not set JPEG XL basic info");
        JxlEncoderDestroy(enc);
        return 0;
    }
    JxlColorEncoding color;
    JxlColorEncodingSetToSRGB(&color, JXL_FALSE);
    if (JxlEncoderSetColorEncoding(enc, &color) != JXL_ENC_SUCCESS) {
        set_err(err, err_len, "could not set JPEG XL colour encoding");
        JxlEncoderDestroy(enc);
        return 0;
    }

    JxlPixelFormat pf;
    pf.num_channels = has_alpha ? 4 : 3;
    pf.data_type = JXL_TYPE_UINT8;
    pf.endianness = JXL_NATIVE_ENDIAN;
    pf.align = 0;

    uint8_t *packed = NULL;
    const uint8_t *input = rgba;
    size_t pixel_count = (size_t)width * (size_t)height;
    if (!has_alpha) {
        packed = (uint8_t *)malloc(pixel_count * 3);
        if (!packed) {
            set_err(err, err_len, "out of memory packing JPEG XL input");
            JxlEncoderDestroy(enc);
            return 0;
        }
        for (size_t i = 0; i < pixel_count; i++) {
            packed[i * 3 + 0] = rgba[i * 4 + 0];
            packed[i * 3 + 1] = rgba[i * 4 + 1];
            packed[i * 3 + 2] = rgba[i * 4 + 2];
        }
        input = packed;
    }
    JxlEncoderStatus st = JxlEncoderAddImageFrame(fs, &pf, input, pixel_count * pf.num_channels);
    free(packed);
    if (st != JXL_ENC_SUCCESS) {
        set_err(err, err_len, "JPEG XL encoder rejected the frame");
        JxlEncoderDestroy(enc);
        return 0;
    }
    JxlEncoderCloseInput(enc);

    size_t cap = (size_t)width * (size_t)height / 2 + 65536;
    if (cap < 65536) cap = 65536;
    uint8_t *buf = (uint8_t *)malloc(cap);
    if (!buf) {
        set_err(err, err_len, "out of memory allocating JPEG XL output");
        JxlEncoderDestroy(enc);
        return 0;
    }
    uint8_t *next = buf;
    size_t avail = cap;
    for (;;) {
        st = JxlEncoderProcessOutput(enc, &next, &avail);
        if (st == JXL_ENC_SUCCESS) break;
        if (st != JXL_ENC_NEED_MORE_OUTPUT) {
            set_err(err, err_len, "JPEG XL encoding failed");
            free(buf);
            JxlEncoderDestroy(enc);
            return 0;
        }
        size_t used = (size_t)(next - buf);
        size_t new_cap = cap * 2;
        uint8_t *nb = (uint8_t *)realloc(buf, new_cap);
        if (!nb) {
            set_err(err, err_len, "out of memory growing JPEG XL output");
            free(buf);
            JxlEncoderDestroy(enc);
            return 0;
        }
        buf = nb;
        cap = new_cap;
        next = buf + used;
        avail = cap - used;
    }
    JxlEncoderDestroy(enc);
    *out_data = buf;
    *out_len = (size_t)(next - buf);
    return 1;
}

int sq_jxl_decode(const uint8_t *data, size_t len, uint8_t **out_rgba, int *out_w, int *out_h,
                  char *err, size_t err_len) {
    if (!data || len == 0 || !out_rgba || !out_w || !out_h) {
        set_err(err, err_len, "invalid JPEG XL decode arguments");
        return 0;
    }
    *out_rgba = NULL;
    *out_w = 0;
    *out_h = 0;

    JxlDecoder *dec = JxlDecoderCreate(NULL);
    if (!dec) {
        set_err(err, err_len, "could not allocate JPEG XL decoder");
        return 0;
    }
    void *runner = JxlThreadParallelRunnerCreate(
        NULL, JxlThreadParallelRunnerDefaultNumWorkerThreads());
    if (runner) {
        JxlDecoderSetParallelRunner(dec, JxlThreadParallelRunner, runner);
    }
    JxlDecoderSetUnpremultiplyAlpha(dec, JXL_TRUE);
    if (JxlDecoderSubscribeEvents(dec, JXL_DEC_BASIC_INFO | JXL_DEC_FULL_IMAGE) != JXL_DEC_SUCCESS) {
        set_err(err, err_len, "could not subscribe to JPEG XL events");
        JxlThreadParallelRunnerDestroy(runner);
        JxlDecoderDestroy(dec);
        return 0;
    }
    JxlColorEncoding color;
    JxlColorEncodingSetToSRGB(&color, JXL_FALSE);
    JxlDecoderSetPreferredColorProfile(dec, &color);
    JxlDecoderSetInput(dec, data, len);
    JxlDecoderCloseInput(dec);

    int w = 0, h = 0, alpha = 0;
    JxlPixelFormat fmt;
    fmt.num_channels = 3;
    fmt.data_type = JXL_TYPE_UINT8;
    fmt.endianness = JXL_NATIVE_ENDIAN;
    fmt.align = 0;
    uint8_t *pixels = NULL;
    size_t pixels_size = 0;
    int finished = 0;

    for (;;) {
        JxlDecoderStatus status = JxlDecoderProcessInput(dec);
        if (status == JXL_DEC_BASIC_INFO) {
            JxlBasicInfo info;
            if (JxlDecoderGetBasicInfo(dec, &info) != JXL_DEC_SUCCESS) {
                set_err(err, err_len, "could not read JPEG XL basic info");
                goto fail;
            }
            w = (int)info.xsize;
            h = (int)info.ysize;
            alpha = info.alpha_bits > 0;
            fmt.num_channels = alpha ? 4 : 3;
            pixels_size = (size_t)w * (size_t)h * fmt.num_channels;
            pixels = (uint8_t *)malloc(pixels_size);
            if (!pixels) {
                set_err(err, err_len, "out of memory allocating JPEG XL pixels");
                goto fail;
            }
        } else if (status == JXL_DEC_NEED_IMAGE_OUT_BUFFER) {
            if (!pixels) {
                set_err(err, err_len, "JPEG XL decoder asked for a buffer before basic info");
                goto fail;
            }
            if (JxlDecoderSetImageOutBuffer(dec, &fmt, pixels, pixels_size) != JXL_DEC_SUCCESS) {
                set_err(err, err_len, "could not set JPEG XL output buffer");
                goto fail;
            }
        } else if (status == JXL_DEC_FULL_IMAGE) {
            finished = 1;
        } else if (status == JXL_DEC_SUCCESS) {
            break;
        } else if (status == JXL_DEC_ERROR) {
            set_err(err, err_len, "JPEG XL decoding failed");
            goto fail;
        } else if (status == JXL_DEC_NEED_MORE_INPUT) {
            set_err(err, err_len, "JPEG XL file is truncated");
            goto fail;
        } else if (status == JXL_DEC_COLOR_ENCODING) {
            /* keep the preferred sRGB output set above */
        }
    }
    JxlThreadParallelRunnerDestroy(runner);
    JxlDecoderDestroy(dec);
    if (!finished || !pixels || w <= 0 || h <= 0) {
        free(pixels);
        set_err(err, err_len, "JPEG XL decoding produced no image");
        return 0;
    }
    if (!alpha) {
        size_t n = (size_t)w * (size_t)h;
        uint8_t *rgba = (uint8_t *)malloc(n * 4);
        if (!rgba) {
            free(pixels);
            set_err(err, err_len, "out of memory expanding JPEG XL pixels");
            return 0;
        }
        for (size_t i = 0; i < n; i++) {
            rgba[i * 4 + 0] = pixels[i * 3 + 0];
            rgba[i * 4 + 1] = pixels[i * 3 + 1];
            rgba[i * 4 + 2] = pixels[i * 3 + 2];
            rgba[i * 4 + 3] = 255;
        }
        free(pixels);
        pixels = rgba;
    }
    *out_rgba = pixels;
    *out_w = w;
    *out_h = h;
    return 1;

fail:
    free(pixels);
    JxlThreadParallelRunnerDestroy(runner);
    JxlDecoderDestroy(dec);
    return 0;
}
