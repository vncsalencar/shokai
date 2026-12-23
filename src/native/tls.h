// OpenSSL, loaded when a connection or a hash first needs it: it is the slowest library to load, and
// most commands never do. After this header its functions are called as usual; one that isn't
// listed below fails to link.
#pragma once
#include <openssl/bn.h>
#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/pem.h>
#include <openssl/rsa.h>
#include <openssl/ssl.h>
#include <openssl/x509v3.h>

#define TLS_FUNCTIONS(X) \
    X(SSL_connect) X(SSL_ctrl) X(SSL_CTX_check_private_key) X(SSL_CTX_ctrl) X(SSL_CTX_free) \
    X(SSL_CTX_load_verify_locations) X(SSL_CTX_new) X(SSL_CTX_set_default_verify_paths) \
    X(SSL_CTX_set_verify) X(SSL_CTX_use_certificate_chain_file) X(SSL_CTX_use_PrivateKey_file) \
    X(SSL_free) X(SSL_get0_param) X(SSL_get1_peer_certificate) X(SSL_get_error) X(SSL_get_verify_result) \
    X(SSL_new) X(SSL_read) X(SSL_set1_host) X(SSL_set_alpn_protos) X(SSL_set_bio) X(SSL_shutdown) \
    X(SSL_write) X(TLS_client_method) X(BIO_clear_flags) X(BIO_free) X(BIO_get_data) \
    X(BIO_get_new_index) X(BIO_meth_new) X(BIO_meth_set_ctrl) X(BIO_meth_set_read) X(BIO_meth_set_write) \
    X(BIO_new) X(BIO_new_mem_buf) X(BIO_set_data) X(BIO_set_flags) X(BIO_set_init) X(BN_bin2bn) \
    X(BN_bn2binpad) X(BN_clear_free) X(BN_cmp) X(BN_CTX_free) X(BN_CTX_new) X(BN_dup) X(BN_free) \
    X(BN_get_rfc2409_prime_1024) X(BN_is_one) X(BN_is_zero) X(BN_mod_exp) X(BN_new) \
    X(BN_priv_rand_range) X(BN_secure_new) X(BN_set_flags) X(BN_set_word) X(BN_sub_word) X(BN_value_one) \
    X(ERR_clear_error) X(ERR_peek_last_error) X(ERR_reason_error_string) X(EVP_aes_128_cbc) \
    X(EVP_CIPHER_CTX_free) X(EVP_CIPHER_CTX_new) X(EVP_CipherFinal_ex) X(EVP_CipherInit_ex) \
    X(EVP_CipherUpdate) X(EVP_Digest) X(EVP_get_digestbyname) X(EVP_md5) X(EVP_PKEY_CTX_free) \
    X(EVP_PKEY_CTX_new) X(EVP_PKEY_CTX_set_rsa_padding) X(EVP_PKEY_encrypt) X(EVP_PKEY_encrypt_init) \
    X(EVP_PKEY_free) X(EVP_sha1) X(EVP_sha256) X(EVP_sha512) X(HMAC) X(OBJ_find_sigid_algs) \
    X(OBJ_nid2sn) X(OPENSSL_cleanse) X(PEM_read_bio_PUBKEY) X(PKCS5_PBKDF2_HMAC) \
    X(X509_digest) X(X509_free) X(X509_get_signature_nid) X(X509_verify_cert_error_string) \
    X(X509_VERIFY_PARAM_set1_ip_asc)

typedef struct {
#define X(name) __typeof__(name) *name;
    TLS_FUNCTIONS(X)
#undef X
} Tls;

// Null, with the reason for `shk_error`, when the library isn't there.
const Tls *shk_tls_load(void);
// For the calls themselves: the program ends when the library isn't there.
const Tls *shk_tls(void);

#ifndef TLS_LOADER
#define SSL_connect shk_tls()->SSL_connect
#define SSL_ctrl shk_tls()->SSL_ctrl
#define SSL_CTX_check_private_key shk_tls()->SSL_CTX_check_private_key
#define SSL_CTX_ctrl shk_tls()->SSL_CTX_ctrl
#define SSL_CTX_free shk_tls()->SSL_CTX_free
#define SSL_CTX_load_verify_locations shk_tls()->SSL_CTX_load_verify_locations
#define SSL_CTX_new shk_tls()->SSL_CTX_new
#define SSL_CTX_set_default_verify_paths shk_tls()->SSL_CTX_set_default_verify_paths
#define SSL_CTX_set_verify shk_tls()->SSL_CTX_set_verify
#define SSL_CTX_use_certificate_chain_file shk_tls()->SSL_CTX_use_certificate_chain_file
#define SSL_CTX_use_PrivateKey_file shk_tls()->SSL_CTX_use_PrivateKey_file
#define SSL_free shk_tls()->SSL_free
#define SSL_get0_param shk_tls()->SSL_get0_param
#define SSL_get1_peer_certificate shk_tls()->SSL_get1_peer_certificate
#define SSL_get_error shk_tls()->SSL_get_error
#define SSL_get_verify_result shk_tls()->SSL_get_verify_result
#define SSL_new shk_tls()->SSL_new
#define SSL_read shk_tls()->SSL_read
#define SSL_set1_host shk_tls()->SSL_set1_host
#define SSL_set_alpn_protos shk_tls()->SSL_set_alpn_protos
#define SSL_set_bio shk_tls()->SSL_set_bio
#define SSL_shutdown shk_tls()->SSL_shutdown
#define SSL_write shk_tls()->SSL_write
#define TLS_client_method shk_tls()->TLS_client_method
#define BIO_clear_flags shk_tls()->BIO_clear_flags
#define BIO_free shk_tls()->BIO_free
#define BIO_get_data shk_tls()->BIO_get_data
#define BIO_get_new_index shk_tls()->BIO_get_new_index
#define BIO_meth_new shk_tls()->BIO_meth_new
#define BIO_meth_set_ctrl shk_tls()->BIO_meth_set_ctrl
#define BIO_meth_set_read shk_tls()->BIO_meth_set_read
#define BIO_meth_set_write shk_tls()->BIO_meth_set_write
#define BIO_new shk_tls()->BIO_new
#define BIO_new_mem_buf shk_tls()->BIO_new_mem_buf
#define BIO_set_data shk_tls()->BIO_set_data
#define BIO_set_flags shk_tls()->BIO_set_flags
#define BIO_set_init shk_tls()->BIO_set_init
#define BN_bin2bn shk_tls()->BN_bin2bn
#define BN_bn2binpad shk_tls()->BN_bn2binpad
#define BN_clear_free shk_tls()->BN_clear_free
#define BN_cmp shk_tls()->BN_cmp
#define BN_CTX_free shk_tls()->BN_CTX_free
#define BN_CTX_new shk_tls()->BN_CTX_new
#define BN_dup shk_tls()->BN_dup
#define BN_free shk_tls()->BN_free
#define BN_get_rfc2409_prime_1024 shk_tls()->BN_get_rfc2409_prime_1024
#define BN_is_one shk_tls()->BN_is_one
#define BN_is_zero shk_tls()->BN_is_zero
#define BN_mod_exp shk_tls()->BN_mod_exp
#define BN_new shk_tls()->BN_new
#define BN_priv_rand_range shk_tls()->BN_priv_rand_range
#define BN_secure_new shk_tls()->BN_secure_new
#define BN_set_flags shk_tls()->BN_set_flags
#define BN_set_word shk_tls()->BN_set_word
#define BN_sub_word shk_tls()->BN_sub_word
#define BN_value_one shk_tls()->BN_value_one
#define ERR_clear_error shk_tls()->ERR_clear_error
#define ERR_peek_last_error shk_tls()->ERR_peek_last_error
#define ERR_reason_error_string shk_tls()->ERR_reason_error_string
#define EVP_aes_128_cbc shk_tls()->EVP_aes_128_cbc
#define EVP_CIPHER_CTX_free shk_tls()->EVP_CIPHER_CTX_free
#define EVP_CIPHER_CTX_new shk_tls()->EVP_CIPHER_CTX_new
#define EVP_CipherFinal_ex shk_tls()->EVP_CipherFinal_ex
#define EVP_CipherInit_ex shk_tls()->EVP_CipherInit_ex
#define EVP_CipherUpdate shk_tls()->EVP_CipherUpdate
#define EVP_Digest shk_tls()->EVP_Digest
#define EVP_get_digestbyname shk_tls()->EVP_get_digestbyname
#define EVP_md5 shk_tls()->EVP_md5
#define EVP_PKEY_CTX_free shk_tls()->EVP_PKEY_CTX_free
#define EVP_PKEY_CTX_new shk_tls()->EVP_PKEY_CTX_new
#define EVP_PKEY_CTX_set_rsa_padding shk_tls()->EVP_PKEY_CTX_set_rsa_padding
#define EVP_PKEY_encrypt shk_tls()->EVP_PKEY_encrypt
#define EVP_PKEY_encrypt_init shk_tls()->EVP_PKEY_encrypt_init
#define EVP_PKEY_free shk_tls()->EVP_PKEY_free
#define EVP_sha1 shk_tls()->EVP_sha1
#define EVP_sha256 shk_tls()->EVP_sha256
#define EVP_sha512 shk_tls()->EVP_sha512
#define HMAC shk_tls()->HMAC
#define OBJ_find_sigid_algs shk_tls()->OBJ_find_sigid_algs
#define OBJ_nid2sn shk_tls()->OBJ_nid2sn
#define OPENSSL_cleanse shk_tls()->OPENSSL_cleanse
#define PEM_read_bio_PUBKEY shk_tls()->PEM_read_bio_PUBKEY
#define PKCS5_PBKDF2_HMAC shk_tls()->PKCS5_PBKDF2_HMAC
#define X509_digest shk_tls()->X509_digest
#define X509_free shk_tls()->X509_free
#define X509_get_signature_nid shk_tls()->X509_get_signature_nid
#define X509_verify_cert_error_string shk_tls()->X509_verify_cert_error_string
#define X509_VERIFY_PARAM_set1_ip_asc shk_tls()->X509_VERIFY_PARAM_set1_ip_asc
#endif
