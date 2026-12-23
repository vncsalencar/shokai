// Passwords in the macOS Keychain, as generic passwords named by service and
// account. Compiled on macOS only.
#include "shk.h"
#include <Security/Security.h>

static CFMutableDictionaryRef query(const uint8_t *service, size_t service_len,
                                    const uint8_t *account, size_t account_len) {
    CFMutableDictionaryRef q = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks,
                                                         &kCFTypeDictionaryValueCallBacks);
    CFStringRef s = CFStringCreateWithBytes(NULL, service, (CFIndex)service_len, kCFStringEncodingUTF8, false);
    CFStringRef a = CFStringCreateWithBytes(NULL, account, (CFIndex)account_len, kCFStringEncodingUTF8, false);
    if (!q || !s || !a) abort();
    CFDictionarySetValue(q, kSecClass, kSecClassGenericPassword);
    CFDictionarySetValue(q, kSecAttrService, s);
    CFDictionarySetValue(q, kSecAttrAccount, a);
    CFRelease(s);
    CFRelease(a);
    return q;
}

static int fail(OSStatus status) {
    char text[512] = "";
    CFStringRef message = SecCopyErrorMessageString(status, NULL);
    if (message) {
        CFStringGetCString(message, text, sizeof text, kCFStringEncodingUTF8);
        CFRelease(message);
    }
    return shk_fail("%s (%d)", *text ? text : "the Keychain failed", (int)status);
}

// The secret's length, -1 when there is none, -2 when it failed.
int64_t shk_vault_get(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len,
                      uint8_t *out, size_t cap) {
    CFMutableDictionaryRef q = query(service, service_len, account, account_len);
    CFDictionarySetValue(q, kSecReturnData, kCFBooleanTrue);
    CFTypeRef found = NULL;
    OSStatus status = SecItemCopyMatching(q, &found);
    CFRelease(q);
    if (status == errSecItemNotFound) return -1;
    if (status) { fail(status); return -2; }
    CFDataRef data = found;
    int64_t len = shk_out((const char *)CFDataGetBytePtr(data), (size_t)CFDataGetLength(data), out, cap);
    CFRelease(found);
    return len;
}

int32_t shk_vault_set(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len,
                      const uint8_t *secret, size_t len) {
    CFMutableDictionaryRef q = query(service, service_len, account, account_len);
    CFDataRef data = CFDataCreate(NULL, secret, (CFIndex)len);
    CFMutableDictionaryRef change = CFDictionaryCreateMutable(NULL, 0, &kCFTypeDictionaryKeyCallBacks,
                                                              &kCFTypeDictionaryValueCallBacks);
    if (!data || !change) abort();
    CFDictionarySetValue(change, kSecValueData, data);
    OSStatus status = SecItemUpdate(q, change);
    if (status == errSecItemNotFound) {
        CFDictionarySetValue(q, kSecValueData, data);
        status = SecItemAdd(q, NULL);
    }
    CFRelease(change);
    CFRelease(data);
    CFRelease(q);
    return status ? fail(status) : 1;
}

int32_t shk_vault_delete(const uint8_t *service, size_t service_len, const uint8_t *account, size_t account_len) {
    CFMutableDictionaryRef q = query(service, service_len, account, account_len);
    OSStatus status = SecItemDelete(q);
    CFRelease(q);
    return status && status != errSecItemNotFound ? fail(status) : 1;
}
