// Builds the Hallmark (FishHash) dataset from the light cache, one 64-byte half item per
// work item. Same steps as fishhash.rs.
#define FNV_PRIME 0x01000193u

__constant ulong RC[24] = {
    0x0000000000000001UL, 0x0000000000008082UL, 0x800000000000808aUL, 0x8000000080008000UL,
    0x000000000000808bUL, 0x0000000080000001UL, 0x8000000080008081UL, 0x8000000000008009UL,
    0x000000000000008aUL, 0x0000000000000088UL, 0x0000000080008009UL, 0x000000008000000aUL,
    0x000000008000808bUL, 0x800000000000008bUL, 0x8000000000008089UL, 0x8000000000008003UL,
    0x8000000000008002UL, 0x8000000000000080UL, 0x000000000000800aUL, 0x800000008000000aUL,
    0x8000000080008081UL, 0x8000000000008080UL, 0x0000000080000001UL, 0x8000000080008008UL};
__constant uint ROTATION[24] = {1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14,
                                27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44};
__constant uint LANE[24] = {10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4,
                            15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1};

static uint16 keccak512(uint16 words)
{
    ulong a[25];
    ulong8 in = as_ulong8(words);
    vstore8(in, 0, a);
    // Keccak padding for a 72-byte block that holds 64 bytes
    a[8] = 0x8000000000000001UL;
    for (int i = 9; i < 25; i++) a[i] = 0;

    for (int r = 0; r < 24; r++) {
        ulong c[5];
        for (int i = 0; i < 5; i++) c[i] = a[i] ^ a[i + 5] ^ a[i + 10] ^ a[i + 15] ^ a[i + 20];
        for (int i = 0; i < 5; i++) {
            ulong d = c[(i + 4) % 5] ^ rotate(c[(i + 1) % 5], 1UL);
            for (int j = 0; j < 25; j += 5) a[j + i] ^= d;
        }
        ulong t = a[1];
        for (int i = 0; i < 24; i++) {
            ulong next = a[LANE[i]];
            a[LANE[i]] = rotate(t, (ulong)ROTATION[i]);
            t = next;
        }
        for (int j = 0; j < 25; j += 5) {
            for (int i = 0; i < 5; i++) c[i] = a[j + i];
            for (int i = 0; i < 5; i++) a[j + i] = c[i] ^ (~c[(i + 1) % 5] & c[(i + 2) % 5]);
        }
        a[0] ^= RC[r];
    }
    return as_uint16(vload8(0, a));
}

#define PARENT(j, word) \
    mix = (mix * FNV_PRIME) ^ cache[(((seed ^ (i + j)) * FNV_PRIME) ^ mix.word) % CACHE_ITEMS];

// dataset is the part whose first half item is `base`.
__kernel void build(__global const uint16 *cache, __global uint16 *dataset, const uint base)
{
    const uint seed = (uint)get_global_id(0);
    uint16 mix = cache[seed % CACHE_ITEMS];
    mix.s0 ^= seed;
    mix = keccak512(mix);
    for (uint i = 0; i < 512; i += 16) {
        PARENT(0, s0) PARENT(1, s1) PARENT(2, s2) PARENT(3, s3)
        PARENT(4, s4) PARENT(5, s5) PARENT(6, s6) PARENT(7, s7)
        PARENT(8, s8) PARENT(9, s9) PARENT(10, sa) PARENT(11, sb)
        PARENT(12, sc) PARENT(13, sd) PARENT(14, se) PARENT(15, sf)
    }
    dataset[seed - base] = keccak512(mix);
}
