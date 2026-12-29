#include <windows.h>
#include <bcrypt.h>

extern "C" int verify_release(const BYTE* key, ULONG size, const BYTE* digest, const BYTE* signature) {
    BCRYPT_ALG_HANDLE alg = nullptr;
    BCRYPT_KEY_HANDLE pub = nullptr;
    if (!BCRYPT_SUCCESS(BCryptOpenAlgorithmProvider(&alg, BCRYPT_RSA_ALGORITHM, nullptr, 0)))
        return 0;
    bool valid = false;
    if (BCRYPT_SUCCESS(BCryptImportKeyPair(alg, nullptr, BCRYPT_RSAPUBLIC_BLOB,
            &pub, const_cast<BYTE*>(key), size, 0))) {
        BCRYPT_PKCS1_PADDING_INFO padding{BCRYPT_SHA256_ALGORITHM};
        valid = BCRYPT_SUCCESS(BCryptVerifySignature(pub, &padding, const_cast<BYTE*>(digest),
            32, const_cast<BYTE*>(signature), 384, BCRYPT_PAD_PKCS1));
        BCryptDestroyKey(pub);
    }
    BCryptCloseAlgorithmProvider(alg, 0);
    return valid;
}
