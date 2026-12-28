#define NFM_ZEN3
#define NFM_DIRECT_XY
#define nfm_mix_avx2 nfm_mix_zen3_xy
#include "mix-avx2.c"
