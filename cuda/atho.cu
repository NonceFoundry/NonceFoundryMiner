#include <cuda_runtime.h>
#include <cstdint>
#include <cstring>
#ifdef _WIN32
#define QT_EXPORT extern "C" __declspec(dllexport)
#else
#define QT_EXPORT extern "C"
#endif
using U = unsigned long long;
using W = unsigned;
#define ATHO_SIMPLE
#include "keccak.cuh"

struct AthoJob { U a[25], target[6]; };
static_assert(sizeof(AthoJob)==31*sizeof(U));
static __device__ __constant__ U rc[24]={0x1ULL,0x8082ULL,0x800000000000808aULL,0x8000000080008000ULL,0x808bULL,0x80000001ULL,0x8000000080008081ULL,0x8000000000008009ULL,0x8aULL,0x88ULL,0x80008009ULL,0x8000000aULL,0x8000808bULL,0x800000000000008bULL,0x8000000000008089ULL,0x8000000000008003ULL,0x8000000000008002ULL,0x8000000000000080ULL,0x800aULL,0x800000008000000aULL,0x8000000080008081ULL,0x8000000000008080ULL,0x80000001ULL,0x8000000080008008ULL};
__global__ void atho_search(const __grid_constant__ AthoJob job,U base,W count,W *hit) {
    W id=blockIdx.x*blockDim.x+threadIdx.x;
    if(id>=count)return;

    U a[25],n=base+id;
    #pragma unroll
    for(int i=0;i<25;i++) a[i]=job.a[i];
    a[1]^=n<<24;
    a[2]^=n>>40;
    #pragma unroll 4
    for(int r=0;r<23;r++)round64(a,rc[r]);
    // The first six output lanes only depend on two rows after pi.
    U c[5],b[8];
    #pragma unroll
    for(int x=0;x<5;x++) c[x]=mix(mix(a[x],a[x+5],a[x+10]),a[x+15],a[x+20]);
    constexpr int idx[]={0,6,12,18,24,3,9,10};
    constexpr int shift[]={0,44,43,21,14,28,20,3};
    #pragma unroll
    for(int i=0;i<8;i++){
        int x=idx[i]%5;
        b[i]=rot(a[idx[i]]^c[(x+4)%5]^rot(c[(x+1)%5],1),shift[i]);
    }
    #pragma unroll
    for(int i=0;i<5;i++) a[i]=b[i]^(~b[(i+1)%5]&b[(i+2)%5]);
    a[0]^=rc[23];
    a[5]=b[5]^(~b[6]&b[7]);
    #pragma unroll
    for(int i=0;i<6;i++) {
        U v=(U(__byte_perm(W(a[i]),0,0x0123))<<32)|__byte_perm(W(a[i]>>32),0,0x0123);
        if(v>job.target[i])return;
        if(v<job.target[i])break;
    }
    atomicMin(hit,id);
}
#define CHECK(op) do {cudaError_t e=(op); if(e!=cudaSuccess)return int(e);} while(0)
QT_EXPORT int atho_init_v1(int bus,int *device,W **hit){
    int count;
    CHECK(cudaGetDeviceCount(&count));
    for(int i=0;i<count;i++){
        int id;
        CHECK(cudaDeviceGetAttribute(&id,cudaDevAttrPciBusId,i));
        if(id!=bus)continue;
        *device=i;
        CHECK(cudaSetDevice(i));
        CHECK(cudaMalloc(hit,sizeof(W)));
        return 0;
    }
    return -1;
}
QT_EXPORT void atho_free_v1(int device,W *hit){
    if(cudaSetDevice(device)==cudaSuccess)cudaFree(hit);
}
QT_EXPORT int atho_scan_v1(int device,W *hit,const U *params,U base,W count,W *out){
    CHECK(cudaSetDevice(device));
    CHECK(cudaMemset(hit,0xff,sizeof(W)));
    AthoJob job;
    memcpy(&job,params,sizeof job);
    atho_search<<<1+(count-1)/128,128>>>(job,base,count,hit);
    CHECK(cudaGetLastError());
    CHECK(cudaMemcpy(out,hit,sizeof(W),cudaMemcpyDeviceToHost));
    return 0;
}
