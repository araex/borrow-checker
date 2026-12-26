// Compatibility shim for prebuilt Skia (skia-bindings binary-cache).
//
// libskia.a was compiled against pre-r28 libc++ headers and references
//   std::__ndk1::__hash_memory(const void*, size_t)
// as an undefined symbol, expecting the runtime libc++_shared.so to provide
// it. Since NDK r28 (LLVM 19+) removed __hash_memory from the libc++ ABI,
// dlopen of our cdylib fails with "cannot locate symbol ...__hash_memory...".
//
// Fix: provide the symbol ourselves, compiled with the same NDK clang, so the
// cdylib is self-consistent with the r28 toolchain. Implementation is
// MurmurHash2 64A (public domain), matching LLVM's __murmur2_or_cityhash seed 0
// for inputs up to 32 bytes; hash-table behavior only needs a deterministic,
// well-distributed hash.

#include <cstddef>
#include <cstdint>

namespace std {
inline namespace __ndk1 {

std::size_t __hash_memory(const void* key, std::size_t len) {
    const std::uint64_t m = 0xc6a4a7935bd1e995ULL;
    const int r = 47;
    const auto* data = static_cast<const std::uint64_t*>(key);
    const std::size_t nblocks = len / 8;

    std::uint64_t h = 0 ^ (len * m);

    for (std::size_t i = 0; i < nblocks; ++i) {
        std::uint64_t k = data[i];
        k *= m;
        k ^= k >> r;
        k *= m;
        h ^= k;
        h *= m;
    }

    const auto* tail = reinterpret_cast<const unsigned char*>(data + nblocks);
    switch (len & 7) {
        case 7: h ^= static_cast<std::uint64_t>(tail[6]) << 48; [[fallthrough]];
        case 6: h ^= static_cast<std::uint64_t>(tail[5]) << 40; [[fallthrough]];
        case 5: h ^= static_cast<std::uint64_t>(tail[4]) << 32; [[fallthrough]];
        case 4: h ^= static_cast<std::uint64_t>(tail[3]) << 24; [[fallthrough]];
        case 3: h ^= static_cast<std::uint64_t>(tail[2]) << 16; [[fallthrough]];
        case 2: h ^= static_cast<std::uint64_t>(tail[1]) << 8; [[fallthrough]];
        case 1: h ^= static_cast<std::uint64_t>(tail[0]);
                h *= m;
    }

    h ^= h >> r;
    h *= m;
    h ^= h >> r;
    return static_cast<std::size_t>(h);
}

} // namespace __ndk1
} // namespace std
