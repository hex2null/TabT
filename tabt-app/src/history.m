#import <Foundation/Foundation.h>
#import <Security/Security.h>

// The main thread opens the key once per layout. Never fall back to plaintext.
static SecKeyRef historyKey;

bool tabt_history_open(const char *layout, bool create) {
    if (historyKey) return true;
    NSString *label = [NSString stringWithFormat:@"%@ history (%s)",
        NSBundle.mainBundle.bundleIdentifier ?: @"TabT", layout];
    NSData *tag = [label dataUsingEncoding:NSUTF8StringEncoding];
    NSDictionary *query = @{
        (__bridge id)kSecClass: (__bridge id)kSecClassKey,
        (__bridge id)kSecAttrKeyClass: (__bridge id)kSecAttrKeyClassPrivate,
        (__bridge id)kSecAttrKeyType: (__bridge id)kSecAttrKeyTypeECSECPrimeRandom,
        (__bridge id)kSecAttrApplicationTag: tag,
        (__bridge id)kSecReturnRef: @YES
    };
    CFTypeRef result = NULL;
    OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &result);
    if (status == errSecSuccess) {
        historyKey = (SecKeyRef)result;
    } else if (status == errSecItemNotFound && create) {
        NSDictionary *attrs = @{
            (__bridge id)kSecAttrKeyType: (__bridge id)kSecAttrKeyTypeECSECPrimeRandom,
            (__bridge id)kSecAttrKeySizeInBits: @256,
            (__bridge id)kSecPrivateKeyAttrs: @{
                (__bridge id)kSecAttrIsPermanent: @YES,
                (__bridge id)kSecAttrApplicationTag: tag,
                (__bridge id)kSecAttrLabel: label
            }
        };
        historyKey = SecKeyCreateRandomKey((__bridge CFDictionaryRef)attrs, NULL);
    }
    return historyKey != NULL;
}

static size_t transform(SecKeyRef key, bool encrypt, const uint8_t *input, size_t len,
                        uint8_t *output, size_t capacity) {
    if (!key) return 0;
    CFDataRef data = CFDataCreateWithBytesNoCopy(NULL, input, len, kCFAllocatorNull);
    if (!data) return 0;
    SecKeyAlgorithm alg = kSecKeyAlgorithmECIESEncryptionStandardVariableIVX963SHA256AESGCM;
    CFDataRef result = NULL;
    if (encrypt) {
        SecKeyRef pub = SecKeyCopyPublicKey(key);
        if (pub) {
            result = SecKeyCreateEncryptedData(pub, alg, data, NULL);
            CFRelease(pub);
        }
    } else {
        result = SecKeyCreateDecryptedData(key, alg, data, NULL);
    }
    CFRelease(data);
    if (!result) return 0;
    size_t n = CFDataGetLength(result);
    if (n > capacity) n = 0;
    if (n) memcpy(output, CFDataGetBytePtr(result), n);
    CFRelease(result);
    return n;
}

size_t tabt_history_transform(bool encrypt, const uint8_t *input, size_t len,
                              uint8_t *output, size_t capacity) {
    return transform(historyKey, encrypt, input, len, output, capacity);
}

// Exercise the same Security.framework path without touching the login Keychain.
bool tabt_history_self_test(void) {
    @autoreleasepool {
        NSDictionary *attrs = @{
            (__bridge id)kSecAttrKeyType: (__bridge id)kSecAttrKeyTypeECSECPrimeRandom,
            (__bridge id)kSecAttrKeySizeInBits: @256
        };
        SecKeyRef key = SecKeyCreateRandomKey((__bridge CFDictionaryRef)attrs, NULL);
        if (!key) return false;
        uint8_t source[] = "sample", encrypted[512], restored[512];
        size_t n = transform(key, true, source, sizeof source, encrypted, sizeof encrypted);
        bool ok = n && transform(key, false, encrypted, n, restored, sizeof restored) == sizeof source
            && !memcmp(source, restored, sizeof source);
        if (ok) {
            encrypted[n-1] ^= 1;
            ok = !transform(key, false, encrypted, n, restored, sizeof restored);
        }
        CFRelease(key);
        return ok;
    }
}
