// Text in the code pages of SQL Server's varchar columns, as UTF-8.
#include "shk.h"
#include <errno.h>
#include <iconv.h>

static size_t put_utf8(uint8_t *out, unsigned c) {
    if (c < 0x80) { out[0] = (uint8_t)c; return 1; }
    if (c < 0x800) { out[0] = (uint8_t)(0xc0 | c >> 6); out[1] = (uint8_t)(0x80 | (c & 63)); return 2; }
    out[0] = (uint8_t)(0xe0 | c >> 12);
    out[1] = (uint8_t)(0x80 | (c >> 6 & 63));
    out[2] = (uint8_t)(0x80 | (c & 63));
    return 3;
}

// The names to try: a second one knows characters the first doesn't.
static void page_names(int page, char first[16], const char **second) {
    *second = NULL;
    snprintf(first, 16, "CP%d", page);
    if (page == 936) strcpy(first, "GB18030");
    if (page == 950) { strcpy(first, "BIG5"); *second = "BIG5-HKSCS"; }
}

// `out` must hold three bytes for each one in. The length written, or -1 when
// the text isn't valid in the page or the system doesn't know the page.
int64_t shk_decode_page(int32_t page, const uint8_t *in, size_t len, uint8_t *out, size_t cap) {
    char first[16];
    const char *second;
    if (cap < len * 3) return -1;
    page_names(page, first, &second);
    iconv_t with = iconv_open("UTF-8", first);
    if (with == (iconv_t)-1) return -1;
    // Vietnamese and Hebrew letters are left apart from their marks, as the
    // server sends them, by converting these pages a byte at a time.
    bool one_by_one = page == 874 || (page >= 1250 && page <= 1258);
    char *from = (char *)in, *to = (char *)out;
    size_t left = len, room = cap;
    while (left) {
        if ((uint8_t)*from < 0x80 && one_by_one) { *to++ = *from++; left--; room--; continue; }
        size_t take = one_by_one ? 1 : left, before = take;
        size_t r = iconv(with, &from, &take, &to, &room);
        left -= before - take;
        if (r != (size_t)-1 && one_by_one) r = iconv(with, NULL, NULL, &to, &room);
        if (r != (size_t)-1) continue;
        uint8_t bad = (uint8_t)*from;
        // Bytes a page leaves out stand for control characters, as browsers
        // and Windows read them.
        unsigned c = 0;
        if (one_by_one && bad >= 0x80 && bad < 0xa0) c = bad;
        else if (page == 1255 && bad == 0xca) c = 0x5ba;
        else if (page == 936 && bad == 0x80) c = 0x20ac;
        else if (page == 932 && bad == 0x80) c = 0x80;
        if (c) {
            size_t n = put_utf8((uint8_t *)to, c);
            to += n; room -= n; from++; left--;
            continue;
        }
        iconv_close(with);
        if (!second) return -1;
        with = iconv_open("UTF-8", second);
        second = NULL;
        if (with == (iconv_t)-1) return -1;
    }
    iconv_close(with);
    return to - (char *)out;
}
