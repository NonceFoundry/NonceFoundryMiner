// Nonce search for the coins with one SHA-3 permutation per hash: QTMC, ATHO and EPROOF.
//
// A state is 50 words, two per lane with the low one first. They are kept apart rather than in
// uint2 because the AMD compiler only finds three-way XORs between single words. Most of the input is the same for a whole
// batch, so the first round works on that part once per batch and adds what the nonce changes.
// The last round finishes the first word of the hash and stops there unless it meets the target.

#if defined(USE_AMD)
#pragma OPENCL EXTENSION cl_amd_media_ops : enable
#define SHIFT(hi, lo, n) amd_bitalign((uint)(hi), (uint)(lo), (uint)(n))
#elif defined(USE_NV)
static inline uint SHIFT(uint hi, uint lo, uint n)
{
    uint r;
    asm("shf.r.wrap.b32 %0, %1, %2, %3;" : "=r"(r) : "r"(lo), "r"(hi), "r"(n));
    return r;
}
#else
#define SHIFT(hi, lo, n) (((hi) << (32 - (n))) | ((lo) >> (n)))
#endif

#ifdef USE_NV
static inline uint XOR3(uint a, uint b, uint c)
{
    uint r;
    asm("lop3.b32 %0, %1, %2, %3, 0x96;" : "=r"(r) : "r"(a), "r"(b), "r"(c));
    return r;
}
static inline uint CHI(uint a, uint b, uint c)
{
    uint r;
    asm("lop3.b32 %0, %1, %2, %3, 0xd2;" : "=r"(r) : "r"(a), "r"(b), "r"(c));
    return r;
}
#else
#define XOR3(a, b, c) ((a) ^ (b) ^ (c))
#define CHI(a, b, c) ((a) ^ (~(b) & (c)))
#endif

#ifdef ATHO
#define WORDS 6
#else
#define WORDS 4
#endif
// The share target follows the hashed words
#ifdef QTMC
#define TARGET 16
#else
#define TARGET 25
#endif
#ifndef UNROLL
#define UNROLL 4
#endif

__constant uint2 RC[24] = {
    (uint2)(0x00000001, 0x00000000), (uint2)(0x00008082, 0x00000000), (uint2)(0x0000808a, 0x80000000),
    (uint2)(0x80008000, 0x80000000), (uint2)(0x0000808b, 0x00000000), (uint2)(0x80000001, 0x00000000),
    (uint2)(0x80008081, 0x80000000), (uint2)(0x00008009, 0x80000000), (uint2)(0x0000008a, 0x00000000),
    (uint2)(0x00000088, 0x00000000), (uint2)(0x80008009, 0x00000000), (uint2)(0x8000000a, 0x00000000),
    (uint2)(0x8000808b, 0x00000000), (uint2)(0x0000008b, 0x80000000), (uint2)(0x00008089, 0x80000000),
    (uint2)(0x00008003, 0x80000000), (uint2)(0x00008002, 0x80000000), (uint2)(0x00000080, 0x80000000),
    (uint2)(0x0000800a, 0x00000000), (uint2)(0x8000000a, 0x80000000), (uint2)(0x80008081, 0x80000000),
    (uint2)(0x00008080, 0x80000000), (uint2)(0x80000001, 0x00000000), (uint2)(0x80008008, 0x80000000)};

// Word `w` of a lane rotated left by `n`. Both are constants, so one case is left after compiling.
#define ROL(SHIFT, v, n, w) \
    ((n) % 32 == 0 ? v[((n) / 32 + (w)) % 2] \
                   : SHIFT(v[((n) / 32 + (w)) % 2], v[((n) / 32 + (w) + 1) % 2], (32 - (n) % 32) % 32))
// Plain shifts, for words that are constant or partly zero
#define SHIFT_PLAIN(hi, lo, n) (((hi) << (32 - (n))) | ((lo) >> (n)))

// Destination, source, its column, the columns left and right of it, rotation
#define LANES(F) \
    F(0, 0, 4, 1, 0) F(1, 6, 0, 2, 44) F(2, 12, 1, 3, 43) F(3, 18, 2, 4, 21) F(4, 24, 3, 0, 14) \
    F(5, 3, 2, 4, 28) F(6, 9, 3, 0, 20) F(7, 10, 4, 1, 3) F(8, 16, 0, 2, 45) F(9, 22, 1, 3, 61) \
    F(10, 1, 0, 2, 1) F(11, 7, 1, 3, 6) F(12, 13, 2, 4, 25) F(13, 19, 3, 0, 8) F(14, 20, 4, 1, 18) \
    F(15, 4, 3, 0, 27) F(16, 5, 4, 1, 36) F(17, 11, 0, 2, 10) F(18, 17, 1, 3, 15) F(19, 23, 2, 4, 56) \
    F(20, 2, 1, 3, 62) F(21, 8, 2, 4, 55) F(22, 14, 3, 0, 39) F(23, 15, 4, 1, 41) F(24, 21, 0, 2, 2)

#define PLAIN3(a, b, c) ((a) ^ (b) ^ (c))

// Theta, rho and pi: everything in a round that is linear
#define LANE(to, from, left, right, n) { \
    uint v[2]; \
    v[0] = XOR(a[2 * from], c[left][0], r[right][0]); \
    v[1] = XOR(a[2 * from + 1], c[left][1], r[right][1]); \
    b[2 * to] = ROL(SHR, v, n, 0); \
    b[2 * to + 1] = ROL(SHR, v, n, 1); }
#define COLUMN(x) \
    c[x][0] = XOR(XOR(a[2 * x], a[2 * x + 10], a[2 * x + 20]), a[2 * x + 30], a[2 * x + 40]); \
    c[x][1] = XOR(XOR(a[2 * x + 1], a[2 * x + 11], a[2 * x + 21]), a[2 * x + 31], a[2 * x + 41]); \
    r[x][0] = SHR(c[x][0], c[x][1], 31); \
    r[x][1] = SHR(c[x][1], c[x][0], 31);
#define LINEAR \
    uint c[5][2], r[5][2]; \
    COLUMN(0) COLUMN(1) COLUMN(2) COLUMN(3) COLUMN(4) \
    LANES(LANE)

#define XOR XOR3
#define SHR SHIFT
static inline __attribute__((always_inline)) void linear(__private const uint *a, __private uint *b) { LINEAR }
#undef XOR
#undef SHR
#define XOR PLAIN3
#define SHR SHIFT_PLAIN
static inline __attribute__((always_inline)) void linear_plain(__private const uint *a, __private uint *b) { LINEAR }

static inline __attribute__((always_inline)) void chi(__private const uint *b, __private uint *a, uint2 rc)
{
#define ROW(y) \
    a[y] = CHI(b[y], b[y + 2], b[y + 4]); \
    a[y + 2] = CHI(b[y + 2], b[y + 4], b[y + 6]); \
    a[y + 4] = CHI(b[y + 4], b[y + 6], b[y + 8]); \
    a[y + 6] = CHI(b[y + 6], b[y + 8], b[y]); \
    a[y + 8] = CHI(b[y + 8], b[y], b[y + 2]);
    ROW(0) ROW(1) ROW(10) ROW(11) ROW(20) ROW(21) ROW(30) ROW(31) ROW(40) ROW(41)
    a[0] ^= rc.x;
    a[1] ^= rc.y;
}

#define SWAP(v) as_uint(as_uchar4(v).s3210)

// The upper half of the nonce must not change within a batch.
__kernel void search(__constant uint *p, ulong base, __global uint *hit, __global ulong *digest, uint trace)
{
    const uint i = get_global_id(0);
    const uint lo = (uint)base + i, hi = (uint)(base >> 32);

    uint a[50], b[50], change[50];
#pragma unroll
    for (int j = 0; j < 50; j++) change[j] = 0;
#ifdef QTMC
#pragma unroll
    for (int j = 0; j < 50; j++) a[j] = j < 32 ? p[j] : 0;
    a[32] = hi << 24;
    a[33] = 0x86000000u | (hi >> 8);
    change[31] = lo << 24;
    change[32] = lo >> 8;
#else
#pragma unroll
    for (int j = 0; j < 50; j++) a[j] = p[j];
#ifdef ATHO
    a[3] ^= hi << 24;
    a[4] ^= hi >> 8;
    change[2] = lo << 24;
    change[3] = lo >> 8;
#else
    // EPROOF: the nonce is big endian and starts at the last byte of lane 4
    a[9] ^= (hi >> 24) << 24;
    a[10] ^= SWAP(hi) >> 8;
    change[10] = SWAP(lo) << 24;
    change[11] = SWAP(lo) >> 8;
#endif
#endif
    linear_plain(a, b);
    linear_plain(change, a);
#pragma unroll
    for (int j = 0; j < 50; j++) b[j] ^= a[j];
    chi(b, a, RC[0]);

    __attribute__((opencl_unroll_hint(UNROLL)))
    for (int n = 1; n < 23; n++) {
        linear(a, b);
        chi(b, a, RC[n]);
    }

    linear(a, b);
    const uint first = CHI(b[0], b[2], b[4]) ^ RC[23].x;
    if (SWAP(first) > p[2 * TARGET + 1] && !(trace && i == 0)) return;
    chi(b, a, RC[23]);
    if (trace && i == 0)
        for (int j = 0; j < WORDS; j++) digest[j] = (ulong)a[2 * j + 1] << 32 | a[2 * j];
    for (int j = 0; j < WORDS; j++) {
        ulong v = (ulong)SWAP(a[2 * j]) << 32 | SWAP(a[2 * j + 1]);
        ulong target = (ulong)p[2 * (TARGET + j) + 1] << 32 | p[2 * (TARGET + j)];
        if (v > target) return;
        if (v < target) break;
    }
#ifdef ATHO
    atomic_min(hit, i);
#else
    uint n = atomic_inc(hit);
    if (n < 128) hit[1 + n] = i;
#endif
}
