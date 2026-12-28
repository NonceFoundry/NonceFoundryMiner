#pragma once
__host__ __device__ static inline U rot(U x,int n) {
#if defined(__CUDA_ARCH__) && __CUDA_ARCH__ == 890
    W l=W(x),h=W(x>>32);
    if(n>=32) { W t=l; l=h; h=t; n-=32; }
    return U(__funnelshift_l(l,h,n))<<32 | __funnelshift_l(h,l,n);
#else
    return n ? (x<<n)|(x>>(64-n)) : x;
#endif
}
__device__ __forceinline__ U mix(U a,U b,U c) {
    W l,h;
    asm("lop3.b32 %0,%1,%2,%3,0x96;" : "=r"(l):"r"(W(a)),"r"(W(b)),"r"(W(c)));
    asm("lop3.b32 %0,%1,%2,%3,0x96;" : "=r"(h):"r"(W(a>>32)),"r"(W(b>>32)),"r"(W(c>>32)));
    return U(h)<<32|l;
}
__device__ __forceinline__ void round64(U *a,U k) {
    constexpr int rho[25]={0,1,62,28,27,36,44,6,55,20,3,10,43,25,39,41,45,15,21,8,18,2,61,56,14};
    U c[5],b[25];
    #pragma unroll
    for(int x=0;x<5;x++) c[x]=mix(mix(a[x],a[x+5],a[x+10]),a[x+15],a[x+20]);
    #pragma unroll
    for(int i=0;i<25;i++){
        int x=i%5,y=i/5;
#ifdef ATHO_SIMPLE
        b[y+5*((2*x+3*y)%5)]=rot(a[i]^c[(x+4)%5]^rot(c[(x+1)%5],1),rho[i]);
#else
        b[y+5*((2*x+3*y)%5)]=rot(mix(a[i],c[(x+4)%5],rot(c[(x+1)%5],1)),rho[i]);
#endif
    }
    #pragma unroll
    for(int i=0;i<25;i++){
        int x=i%5,t=i-x;
        a[i]=b[i]^(~b[t+(x+1)%5]&b[t+(x+2)%5]);
    }
    a[0]^=k;
}
