#include <cuda_runtime.h>
#include "vnm.cl"
#ifdef _WIN32
#define EXPORT extern "C" __declspec(dllexport)
#else
#define EXPORT extern "C"
#endif
struct Buffers {
    Word *in=nullptr,*out=nullptr;
    ~Buffers(){if(in)cudaFree(in);if(out)cudaFree(out);}
};
#define CHECK(expr) do{auto e=(expr);if(e!=cudaSuccess)return int(e);}while(0)
EXPORT int vnm_scan_v3(int device,const void *header,unsigned start,unsigned n,void *output,unsigned filter){
    if(n==0||n%128||n>262144||start>0xffffffffu-(n-1))return -1;
    CHECK(cudaSetDevice(device));
    static thread_local Buffers b;
    static thread_local int current=-1;
    if(current!=device){
        if(current>=0){CHECK(cudaSetDevice(current));cudaFree(b.in);cudaFree(b.out);b.in=b.out=nullptr;CHECK(cudaSetDevice(device));}
        current=device;
    }
    if(!b.in) CHECK(cudaMalloc(&b.in,112));
    if(!b.out) CHECK(cudaMalloc(&b.out,262144*32));
    CHECK(cudaMemcpy(b.in,header,filter?112:80,cudaMemcpyHostToDevice));
    if(filter) CHECK(cudaMemset(b.out,0,n/8));
    vnm_hash<<<n/128,128>>>(b.in,start,b.out,filter);
    CHECK(cudaGetLastError());
    CHECK(cudaMemcpy(output,b.out,filter?n/8:n*32,cudaMemcpyDeviceToHost));
    return 0;
}

EXPORT int vnm_bus(int device){
    int bus;
    return cudaDeviceGetAttribute(&bus,cudaDevAttrPciBusId,device)==cudaSuccess ? bus : -1;
}

EXPORT int vnm_count(){int n=0;return cudaGetDeviceCount(&n)==cudaSuccess?n:-1;}
