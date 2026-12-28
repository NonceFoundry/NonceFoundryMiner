/* Keep the same SMix code and prefetch policy, skipping the XY round trip. */
#define NFM_DIRECT_XY
#define nfm_mix_avx2 nfm_mix_xy
#include "mix-avx2.c"
