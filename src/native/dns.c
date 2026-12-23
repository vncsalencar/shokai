// The two DNS lookups a `mongodb+srv` URL needs. Answers come back as lines of text: a target, a
// tab and a port for SRV; for TXT, a record's strings joined.
#include "shk.h"
#include <arpa/nameser.h>
#include <netdb.h>
#include <netinet/in.h>
#include <resolv.h>

// The answer's text, whole length returned. A failed lookup is the byte 1 and the reason; no records is no text.
static int64_t lookup(const uint8_t *name, size_t len, int type, uint8_t *out, size_t cap) {
    static _Thread_local uint8_t answer[65536];
    char *host = shk_cstr(name, len);
    struct __res_state state;
    memset(&state, 0, sizeof state);
    int got = -1;
    const char *why = "the system's DNS settings can't be read";
    if (res_ninit(&state) == 0) {
        got = res_nquery(&state, host, ns_c_in, type, answer, sizeof answer);
        if (got < 0) why = state.res_h_errno == NO_DATA || state.res_h_errno == HOST_NOT_FOUND ? "" : hstrerror(state.res_h_errno);
        res_nclose(&state);
    }
    free(host);
    ns_msg msg;
    if (got >= 0 && ns_initparse(answer, got, &msg) < 0) { got = -1; why = "the DNS answer can't be read"; }
    if (got < 0) {
        char line[256];
        int n = *why ? snprintf(line, sizeof line, "\x01%s", why) : 0;
        shk_out(line, (size_t)n, out, cap);
        return n;
    }
    size_t used = 0;
    for (int i = 0; i < ns_msg_count(msg, ns_s_an); i++) {
        ns_rr rr;
        if (ns_parserr(&msg, ns_s_an, i, &rr) < 0 || ns_rr_type(rr) != type) continue;
        const uint8_t *data = ns_rr_rdata(rr), *end = data + ns_rr_rdlen(rr);
        char line[NS_MAXDNAME + 16];
        if (type == ns_t_srv) {
            char target[NS_MAXDNAME];
            if (end - data < 7) continue;
            if (ns_name_uncompress(ns_msg_base(msg), ns_msg_end(msg), data + 6, target, sizeof target) < 0) continue;
            int n = snprintf(line, sizeof line, "%s\t%u\n", target, ns_get16(data + 4));
            if (used < cap) shk_out(line, (size_t)n, out + used, cap - used);
            used += (size_t)n;
            continue;
        }
        while (data < end) {
            size_t n = *data++;
            if (n > (size_t)(end - data)) n = (size_t)(end - data);
            if (used < cap) shk_out((const char *)data, n, out + used, cap - used);
            used += n;
            data += n;
        }
        if (used < cap) out[used] = '\n';
        used++;
    }
    return (int64_t)used;
}
int64_t shk_dns_srv(const uint8_t *name, size_t len, uint8_t *out, size_t cap) { return lookup(name, len, ns_t_srv, out, cap); }
int64_t shk_dns_txt(const uint8_t *name, size_t len, uint8_t *out, size_t cap) { return lookup(name, len, ns_t_txt, out, cap); }
