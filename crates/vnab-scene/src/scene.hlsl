// Independently reconstructed from the game's DXBC; no game bytecode embedded.
cbuffer Draw : register(b0) {
    float4 basis;
    float4 offsetCanvas;
    float4 textureSize;
    float4 color;
    float4 maskParams; // T, invert, UV.x, UV.y
};
Texture2D mainTexture:register(t0);
Texture2D alphaTexture:register(t1);
SamplerState mainSampler:register(s0);
SamplerState alphaSampler:register(s1);
struct Vertex {float4 pos:SV_POSITION;float2 uv:TEXCOORD0;};
Vertex vs(uint index:SV_VertexID){
    Vertex o;float2 uv=float2(index&1,index>>1);float2 p=uv*textureSize.xy;
    p=float2(dot(p,basis.xz),dot(p,basis.yw))+offsetCanvas.xy;
    o.pos=float4(p.x/offsetCanvas.z*2-1,1-p.y/offsetCanvas.w*2,0,1);o.uv=uv;return o;
}
float4 ps(Vertex v):SV_Target {
    float4 c=mainTexture.Sample(mainSampler,v.uv);
    c.rgb=c.a>0?c.rgb/c.a:float3(0,0,0);
    return c*color;
}
float4 mask(Vertex v):SV_Target {
    float2 uv=float2(v.uv.x+maskParams.z,1-abs(maskParams.y-(1-v.uv.y)-maskParams.w));
    float a=mainTexture.Sample(mainSampler,uv).a;
    float b=alphaTexture.Sample(alphaSampler,v.uv).a;
    float q=2*b*b+a*a*a;float lo=saturate(q*0.5);float hi=saturate(q*1.2);
    float x=saturate((1-1.5*maskParams.x-lo)/(hi-lo));
    return float4(color.rgb,a*(1-x*x*(3-2*x)));
}

// Cat’sKiss SharedGrab variants recovered from the actual D3D11 program.
Texture2D grabTexture:register(t2);
float4 grab(Vertex v):SV_Target {
    float4 c=mainTexture.Sample(mainSampler,v.uv);
    c.rgb=c.a>0?c.rgb/c.a:float3(0,0,0);
    c*=color;
    c.rgb+=grabTexture.Load(int3(uint2(v.pos.xy),0)).rgb-maskParams.x;
    return c;
}
