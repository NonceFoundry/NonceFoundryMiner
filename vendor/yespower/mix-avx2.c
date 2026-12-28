#if defined(_MSC_VER) && !defined(__SSE__)
#define __SSE__ 1
#endif
#include <immintrin.h>
#define NFM_MIX_ONLY
#include "yespower-opt.c"
