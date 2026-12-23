// Passwords in the Windows Credential Manager, as generic credentials named
// `account.service` that hold UTF-16. Compiled on Windows only.
#include "shk.h"
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <wincred.h>

static wchar_t *wide(const char *text, size_t len, int *count) {
    int n = len ? MultiByteToWideChar(CP_UTF8, 0, text, (int)len, NULL, 0) : 0;
    wchar_t *out = calloc((size_t)n + 1, sizeof *out);
    if (!out) abort();
    if (n) MultiByteToWideChar(CP_UTF8, 0, text, (int)len, out, n);
    if (count) *count = n;
    return out;
}

static wchar_t *target(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len) {
    size_t len = account_len + 1 + service_len;
    char *name = malloc(len);
    if (!name) abort();
    memcpy(name, account, account_len);
    name[account_len] = '.';
    memcpy(name + account_len + 1, service, service_len);
    wchar_t *out = wide(name, len, NULL);
    free(name);
    return out;
}

static int fail(DWORD error) {
    char text[512] = "";
    DWORD n = FormatMessageA(FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS, NULL, error, 0, text, sizeof text, NULL);
    while (n && (text[n - 1] == '\n' || text[n - 1] == '\r')) text[--n] = 0;
    return shk_fail("%s (%lu)", n ? text : "the Credential Manager failed", (unsigned long)error);
}

// The secret's length, -1 when there is none, -2 when it failed.
int64_t shk_vault_get(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len,
                      uint8_t *out, size_t cap) {
    wchar_t *name = target(service, service_len, account, account_len);
    CREDENTIALW *found = NULL;
    BOOL ok = CredReadW(name, CRED_TYPE_GENERIC, 0, &found);
    DWORD error = GetLastError();
    free(name);
    if (!ok) {
        if (error == ERROR_NOT_FOUND) return -1;
        fail(error);
        return -2;
    }
    const wchar_t *blob = (const wchar_t *)found->CredentialBlob;
    int count = (int)(found->CredentialBlobSize / sizeof *blob);
    int len = count ? WideCharToMultiByte(CP_UTF8, 0, blob, count, NULL, 0, NULL, NULL) : 0;
    char *text = malloc((size_t)len + 1);
    if (!text) abort();
    if (len) WideCharToMultiByte(CP_UTF8, 0, blob, count, text, len, NULL, NULL);
    shk_out(text, (size_t)len, out, cap);
    SecureZeroMemory(text, (size_t)len);
    free(text);
    SecureZeroMemory(found->CredentialBlob, found->CredentialBlobSize);
    CredFree(found);
    return len;
}

int32_t shk_vault_set(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len,
                      const uint8_t *secret, size_t len) {
    int count;
    wchar_t *name = target(service, service_len, account, account_len);
    wchar_t *user = wide((const char *)account, account_len, NULL), *blob = wide((const char *)secret, len, &count);
    CREDENTIALW c = {
        .Type = CRED_TYPE_GENERIC,
        .TargetName = name,
        .UserName = user,
        .CredentialBlob = (BYTE *)blob,
        .CredentialBlobSize = (DWORD)((size_t)count * sizeof *blob),
        .Persist = CRED_PERSIST_ENTERPRISE,
    };
    BOOL ok = CredWriteW(&c, 0);
    DWORD error = GetLastError();
    SecureZeroMemory(blob, (size_t)count * sizeof *blob);
    free(blob);
    free(user);
    free(name);
    return ok ? 1 : fail(error);
}

int32_t shk_vault_delete(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len) {
    wchar_t *name = target(service, service_len, account, account_len);
    BOOL ok = CredDeleteW(name, CRED_TYPE_GENERIC, 0);
    DWORD error = GetLastError();
    free(name);
    return ok || error == ERROR_NOT_FOUND ? 1 : fail(error);
}
