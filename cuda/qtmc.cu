#include <cuda_runtime.h>
#include <cstdint>
#include <cstring>
#ifdef _WIN32
#define QT_EXPORT extern "C" __declspec(dllexport)
#else
#define QT_EXPORT extern "C"
#endif
QT_EXPORT int qt_version() { return 1; }
using U = unsigned long long;
using W = unsigned;
struct Job { U a[25], target[4]; };
struct Output { W hit[129]; U digest[4]; };


#include "keccak.cuh"
template<bool Pre> __global__ void search(const __grid_constant__ Job job,U base,W count,Output *out,bool trace) {
    W id=blockIdx.x*blockDim.x+threadIdx.x;
    if(id>=count) return;
    constexpr int rho[25]={0,1,62,28,27,36,44,6,55,20,3,10,43,25,39,41,45,15,21,8,18,2,61,56,14};
    constexpr U rc[24]={0x1ULL,0x8082ULL,0x800000000000808aULL,0x8000000080008000ULL,0x808bULL,0x80000001ULL,0x8000000080008081ULL,0x8000000000008009ULL,0x8aULL,0x88ULL,0x80008009ULL,0x8000000aULL,0x8000808bULL,0x800000000000008bULL,0x8000000000008089ULL,0x8000000000008003ULL,0x8000000000008002ULL,0x8000000000000080ULL,0x800aULL,0x800000008000000aULL,0x8000000080008081ULL,0x8000000000008080ULL,0x80000001ULL,0x8000000080008008ULL};
    U n=base+id,a[25];
    #pragma unroll
    for(int i=0;i<25;i++) a[i]=job.a[i];
    U lo=n<<56,hi=n>>8;
    if constexpr(Pre) {
        // Only two input lanes and their contributions to column parity vary.
        U delta[5]={rot(hi,1),lo,hi,0,rot(lo,1)},b[25];
        #pragma unroll
        for(int i=0;i<25;i++){
            int x=i%5,y=i/5,j=y+5*((2*x+3*y)%5);
            b[j]=a[j]^rot(delta[x]^(i==15?lo:i==16?hi:0),rho[i]);
        }
        #pragma unroll
        for(int i=0;i<25;i++){
            int x=i%5,t=i-x;
            a[i]=b[i]^(~b[t+(x+1)%5]&b[t+(x+2)%5]);
        }
        a[0]^=rc[0];
    } else {
        a[15]^=lo; a[16]^=hi;
    }
    #pragma unroll
    for(int r=Pre?1:0;r<24;r++) round64(a,rc[r]);
    if(trace && !id) {
        #pragma unroll
        for(int i=0;i<4;i++) out->digest[i]=a[i];
    }
    #pragma unroll
    for(int i=0;i<4;i++){
        W l=a[i],h=a[i]>>32;
        U v=(U(__byte_perm(l,0,0x0123))<<32)|__byte_perm(h,0,0x0123);
        if(v>job.target[i])return;
        if(v<job.target[i])break;
    }
    W pos=atomicAdd(out->hit,1u);
    if(pos<128)out->hit[pos+1]=id;
}
struct State { Job job; Output *gpu; int device; bool pre; int threads; };
#define CHECK(op) do {cudaError_t e=(op); if(e!=cudaSuccess)return int(e);} while(0)
QT_EXPORT int qt_init(State **ptr,int bus,int pre) {
    int count;
    CHECK(cudaGetDeviceCount(&count));
    for(int i=0;i<count;i++){
        int b;
        CHECK(cudaDeviceGetAttribute(&b,cudaDevAttrPciBusId,i));
        if(b!=bus)continue;
        CHECK(cudaSetDevice(i));
        int major,minor;
        CHECK(cudaDeviceGetAttribute(&major,cudaDevAttrComputeCapabilityMajor,i));
        CHECK(cudaDeviceGetAttribute(&minor,cudaDevAttrComputeCapabilityMinor,i));
        Output *out;
        CHECK(cudaMalloc(&out,sizeof(Output)));
        *ptr=new State{{},out,i,bool(pre),major==8 && minor==9 ? 128 : 256};
        return 0;
    }
    return -1;
}
QT_EXPORT int qt_threads(const State *s){ return s->threads; }
QT_EXPORT void qt_free(State *s){
    cudaSetDevice(s->device); cudaFree(s->gpu); delete s;
}
QT_EXPORT void qt_load(State *s,const unsigned char *p){
    constexpr int rho[25]={0,1,62,28,27,36,44,6,55,20,3,10,43,25,39,41,45,15,21,8,18,2,61,56,14};
    Job j{};
    memcpy(j.a,p,127);
    memcpy(j.target,p+128,32);
    j.a[16]=0x8600000000000000ULL;
    s->job=j;
    if(!s->pre)return;
    U c[5]={};
    for(int i=0;i<25;i++)c[i%5]^=j.a[i];
    for(int i=0;i<25;i++){
        int x=i%5,y=i/5;
        s->job.a[y+5*((2*x+3*y)%5)]=rot(j.a[i]^c[(x+4)%5]^rot(c[(x+1)%5],1),rho[i]);
    }
}
QT_EXPORT int qt_scan(State *s,U base,W count,W *hits,U *trace){
    CHECK(cudaSetDevice(s->device));
    CHECK(cudaMemset(s->gpu,0,sizeof(W)));
    W blocks=(count+s->threads-1)/s->threads;
    if(s->pre) search<true><<<blocks,s->threads>>>(s->job,base,count,s->gpu,trace!=nullptr);
    else search<false><<<blocks,s->threads>>>(s->job,base,count,s->gpu,trace!=nullptr);
    CHECK(cudaGetLastError());
    CHECK(cudaMemcpy(hits,s->gpu,sizeof(Output::hit),cudaMemcpyDeviceToHost));
    if(trace) CHECK(cudaMemcpy(trace,&s->gpu->digest,sizeof(Output::digest),cudaMemcpyDeviceToHost));
    return 0;
}
