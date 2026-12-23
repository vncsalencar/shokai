// The encrypted session of the Secret Service: Diffie-Hellman over the 1024-bit group of RFC 2409,
// HKDF with SHA-256 for a key, and AES-128-CBC. Weak by today's measure, but it is the only
// algorithm the services know, and it keeps passwords from whoever only watches the bus.
#include "shk.h"
#include <openssl/bn.h>
#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>

enum { WIDTH = 128, KEY = 16 };

// A new pair of keys. Both are written at the full width of the group.
int32_t shk_session_pair(uint8_t *secret, size_t secret_cap, uint8_t *open, size_t open_cap) {
    if (secret_cap != WIDTH || open_cap != WIDTH) return shk_fail("a key needs %d bytes", WIDTH);
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *p = BN_get_rfc2409_prime_1024(NULL), *g = BN_new(), *x = BN_secure_new(), *y = BN_new();
    int ok = ctx && p && g && x && y && BN_set_word(g, 2);
    do ok = ok && BN_priv_rand_range(x, p); while (ok && (BN_is_zero(x) || BN_is_one(x)));
    BN_set_flags(x, BN_FLG_CONSTTIME);
    ok = ok && BN_mod_exp(y, g, x, p, ctx) && BN_bn2binpad(x, secret, WIDTH) == WIDTH && BN_bn2binpad(y, open, WIDTH) == WIDTH;
    BN_free(p), BN_free(g), BN_clear_free(x), BN_free(y), BN_CTX_free(ctx);
    return ok ? 1 : shk_fail("couldn't make keys for the session");
}

// The key both sides come to, from our secret one and their open one.
int32_t shk_session_key(const uint8_t *secret, size_t secret_len, const uint8_t *theirs, size_t len, uint8_t *key, size_t cap) {
    if (cap != KEY || !len || len > WIDTH) return shk_fail("the service sent a key of an unexpected size");
    BN_CTX *ctx = BN_CTX_new();
    BIGNUM *p = BN_get_rfc2409_prime_1024(NULL), *top = p ? BN_dup(p) : NULL;
    BIGNUM *x = BN_secure_new(), *y = BN_bin2bn(theirs, (int)len, NULL), *s = BN_secure_new();
    uint8_t shared[WIDTH], first[32], block[32], salt[32] = {0}, one = 1;
    unsigned n = 0;
    int ok = ctx && top && x && y && s && BN_sub_word(top, 1) && BN_bin2bn(secret, (int)secret_len, x);
    // 0, 1 and p-1 would give a secret anyone can guess.
    ok = ok && BN_cmp(y, BN_value_one()) > 0 && BN_cmp(y, top) < 0;
    if (ok) BN_set_flags(x, BN_FLG_CONSTTIME);
    ok = ok && BN_mod_exp(s, y, x, p, ctx) && BN_bn2binpad(s, shared, WIDTH) == WIDTH;
    ok = ok && HMAC(EVP_sha256(), salt, sizeof salt, shared, WIDTH, first, &n) && HMAC(EVP_sha256(), first, sizeof first, &one, 1, block, &n);
    if (ok) memcpy(key, block, KEY);
    OPENSSL_cleanse(shared, sizeof shared), OPENSSL_cleanse(first, sizeof first), OPENSSL_cleanse(block, sizeof block);
    BN_free(p), BN_free(top), BN_clear_free(x), BN_free(y), BN_clear_free(s), BN_CTX_free(ctx);
    return ok ? 1 : shk_fail("the service sent a key that can't be used");
}

// Encrypts (or decrypts) `in`, and returns the length, or -1. `out` needs 16 bytes more than `in`.
int64_t shk_session_crypt(int32_t encrypt, const uint8_t *key, size_t key_len, const uint8_t *iv, size_t iv_len,
                          const uint8_t *in, size_t len, uint8_t *out, size_t cap) {
    if (key_len != KEY || iv_len != 16) return shk_fail("the service sent a secret without its vector") - 1;
    if (cap < len + 16 || len > INT32_MAX - 16) return shk_fail("a secret is too long") - 1;
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    int a = 0, b = 0;
    int ok = ctx && EVP_CipherInit_ex(ctx, EVP_aes_128_cbc(), NULL, key, iv, encrypt) && EVP_CipherUpdate(ctx, out, &a, in, (int)len) &&
             EVP_CipherFinal_ex(ctx, out + a, &b);
    EVP_CIPHER_CTX_free(ctx);
    return ok ? a + b : shk_fail(encrypt ? "couldn't encrypt a secret" : "couldn't decrypt a secret") - 1;
}
