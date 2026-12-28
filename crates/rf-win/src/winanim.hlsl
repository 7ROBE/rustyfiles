// Pure-Rust D3D11 + DirectComposition HLSL shaders for RustyFiles GPU Window Animations.
// All shaders output premultiplied BGRA alpha for DXGI_ALPHA_MODE_PREMULTIPLIED DirectComposition.

Texture2D<float4> sourceTexture : register(t0);
SamplerState linearSampler : register(s0);

// -----------------------------------------------------------------------------
// 1. Scale / Slide / Swell / Workspace Slide & Fade (real window texture quad)
// -----------------------------------------------------------------------------
cbuffer QuadConstants : register(b0)
{
    float2 outputSize;
    float2 rectOrigin;
    float2 rectSize;
    float opacity;
    float cornerRadius;
};

struct QuadVSOut
{
    float4 position : SV_POSITION;
    float2 uv : TEXCOORD0;
};

QuadVSOut VSQuad(uint vid : SV_VertexID)
{
    QuadVSOut o;
    float2 uv = float2(vid & 1u, (vid >> 1u) & 1u);
    float2 px = rectOrigin + uv * rectSize;
    o.position = float4(
        px.x * (2.0f / outputSize.x) - 1.0f,
        1.0f - px.y * (2.0f / outputSize.y),
        0.0f, 1.0f);
    o.uv = uv;
    return o;
}

float RoundedMask(float2 pxPos, float2 size, float radius)
{
    if (radius <= 0.5f) return 1.0f;
    float r = min(radius, min(size.x, size.y) * 0.5f);
    float2 q = abs(pxPos - size * 0.5f) - (size * 0.5f - r);
    float dist = length(max(q, 0.0f)) + min(max(q.x, q.y), 0.0f) - r;
    return saturate(0.5f - dist);
}

float4 PSQuad(QuadVSOut i) : SV_TARGET
{
    float4 col = sourceTexture.Sample(linearSampler, i.uv);
    float mask = RoundedMask(i.uv * rectSize, rectSize, cornerRadius);
    float a = col.a * opacity * mask;
    return float4(col.rgb * a, a);
}

// -----------------------------------------------------------------------------
// 2. Authentic Two-Stage macOS Genie Funnel Mesh (dense 2-vertex strip,
//    real inverse-mapped texture warping into/out of the exact Dock icon)
// -----------------------------------------------------------------------------
cbuffer GenieConstants : register(b0)
{
    float2 gOutputSize;
    float2 gSourceSize;
    float2 gSourceOrigin;
    float2 gDockPos;
    float gNeckWidth;
    float gMorphTime; // 0 = full untouched window, 1 = fully inside Dock icon
    float gOpacity;
    float gSpread;
    uint gEdge; // 0 = bottom, 1 = top, 2 = left, 3 = right
    uint gSteps;
    float2 gPad;
};

float SmoothStep01(float e0, float e1, float x)
{
    float t = saturate((x - e0) / max(e1 - e0, 0.0001f));
    return t * t * (3.0f - 2.0f * t);
}

// Computes the horizontal [left, right] (for bottom/top Dock) or vertical [top, bottom] (for
// left/right Dock) funnel bounds at position `pos` along the travel axis.
float2 GenieFunnelBounds(float pos)
{
    bool vertical = gEdge >= 2u;
    bool toHigh = (gEdge == 0u || gEdge == 3u); // bottom or right
    float p = saturate(gMorphTime);
    float funnelAmt = SmoothStep01(0.0f, 0.46f, p);

    if (vertical)
    {
        float farEdge = toHigh ? gSourceOrigin.x : (gSourceOrigin.x + gSourceSize.x);
        float span = toHigh ? max(gDockPos.x - farEdge, 40.0f) : max(farEdge - gDockPos.x, 40.0f);
        float s = toHigh ? saturate((pos - farEdge) / span) : saturate((farEdge - pos) / span);
        float curve = s * s * (3.0f - 2.0f * s);
        float w = curve * funnelAmt;

        float srcMin = gSourceOrigin.y;
        float srcMax = gSourceOrigin.y + gSourceSize.y;
        float dstMin = gDockPos.y - gNeckWidth * 0.5f;
        float dstMax = gDockPos.y + gNeckWidth * 0.5f;
        return float2(lerp(srcMin, dstMin, w), lerp(srcMax, dstMax, w));
    }
    else
    {
        float farEdge = toHigh ? gSourceOrigin.y : (gSourceOrigin.y + gSourceSize.y);
        float span = toHigh ? max(gDockPos.y - farEdge, 40.0f) : max(farEdge - gDockPos.y, 40.0f);
        float s = toHigh ? saturate((pos - farEdge) / span) : saturate((farEdge - pos) / span);
        float curve = s * s * (3.0f - 2.0f * s);
        float w = curve * funnelAmt;

        float srcMin = gSourceOrigin.x;
        float srcMax = gSourceOrigin.x + gSourceSize.x;
        float dstMin = gDockPos.x - gNeckWidth * 0.5f;
        float dstMax = gDockPos.x + gNeckWidth * 0.5f;
        return float2(lerp(srcMin, dstMin, w), lerp(srcMax, dstMax, w));
    }
}

struct GenieVSOut
{
    float4 position : SV_POSITION;
    float sourceAxis : TEXCOORD0;
};

GenieVSOut VSGenie(uint vid : SV_VertexID)
{
    GenieVSOut o;
    bool vertical = gEdge >= 2u;
    bool toHigh = (gEdge == 0u || gEdge == 3u);
    uint step = vid >> 1u;
    float side = float(vid & 1u);
    float axis = min(float(step) / max(float(gSteps), 1.0f), 1.0f);

    float p = saturate(gMorphTime);
    // Leading edge (closest to Dock) pulls into the Dock icon during the first 44%,
    // trailing edge starts gently at 14% and glides down through the curved funnel to 100%.
    float leadT = SmoothStep01(0.0f, 0.44f, p);
    float trailT = SmoothStep01(0.14f, 1.0f, p);

    float2 outPx;
    if (vertical)
    {
        float leftX = gSourceOrigin.x;
        float rightX = gSourceOrigin.x + gSourceSize.x;
        float curLeft = toHigh ? lerp(leftX, gDockPos.x, trailT) : lerp(leftX, gDockPos.x, leadT);
        float curRight = toHigh ? lerp(rightX, gDockPos.x, leadT) : lerp(rightX, gDockPos.x, trailT);
        float x = lerp(curLeft, curRight, axis);
        float2 yBounds = GenieFunnelBounds(x);
        outPx = float2(x, lerp(yBounds.x, yBounds.y, side));
    }
    else
    {
        float topY = gSourceOrigin.y;
        float botY = gSourceOrigin.y + gSourceSize.y;
        float curTop = toHigh ? lerp(topY, gDockPos.y, trailT) : lerp(topY, gDockPos.y, leadT);
        float curBot = toHigh ? lerp(botY, gDockPos.y, leadT) : lerp(botY, gDockPos.y, trailT);
        float y = lerp(curTop, curBot, axis);
        float2 xBounds = GenieFunnelBounds(y);
        outPx = float2(lerp(xBounds.x, xBounds.y, side), y);
    }

    o.position = float4(
        outPx.x * (2.0f / gOutputSize.x) - 1.0f,
        1.0f - outPx.y * (2.0f / gOutputSize.y),
        0.0f, 1.0f);
    o.sourceAxis = axis;
    return o;
}

float4 PSGenie(GenieVSOut i) : SV_TARGET
{
    bool vertical = gEdge >= 2u;
    float axis = saturate(i.sourceAxis);

    float2 uv;
    if (vertical)
    {
        float2 yBounds = GenieFunnelBounds(i.position.x);
        float span = max(yBounds.y - yBounds.x, 1.0f);
        float v = (i.position.y - yBounds.x) / span;
        if (v < 0.0f || v > 1.0f) discard;
        uv = float2(axis, v);
    }
    else
    {
        float2 xBounds = GenieFunnelBounds(i.position.y);
        float span = max(xBounds.y - xBounds.x, 1.0f);
        float u = (i.position.x - xBounds.x) / span;
        if (u < 0.0f || u > 1.0f) discard;
        uv = float2(u, axis);
    }
    float4 col = sourceTexture.Sample(linearSampler, uv);
    float a = col.a * gOpacity;
    return float4(col.rgb * a, a);
}

// -----------------------------------------------------------------------------
// 3. Instanced Real-Pixel Particle Effects (Square Shatter + Thanos Snap Dust)
// -----------------------------------------------------------------------------
cbuffer ParticleConstants : register(b0)
{
    float2 pOutputSize;
    float2 pSourceSize;
    float2 pSourceOrigin;
    float pProgress;
    uint pBlockSize;
    uint pMode; // 0 = Square Shatter, 1 = Thanos Snap Dissolve
    float3 pPad;
};

struct ParticleVSOut
{
    float4 position : SV_POSITION;
    float2 uv : TEXCOORD0;
    nointerpolation float opacity : TEXCOORD1;
};

ParticleVSOut VSParticle(uint vid : SV_VertexID, uint iid : SV_InstanceID)
{
    ParticleVSOut o;
    uint sz = max(2u, pBlockSize);
    uint2 srcDim = max(uint2(pSourceSize), uint2(1u, 1u));
    uint cols = (srcDim.x + sz - 1u) / sz;
    uint2 blkOrig = uint2((iid % cols) * sz, (iid / cols) * sz);
    uint2 blkExt = min(uint2(sz, sz), srcDim - blkOrig);

    uint h = blkOrig.x * 73856093u ^ blkOrig.y * 19349663u ^ 0x9E3779B9u;
    float r1 = float((h) & 1023u) / 1023.0f;
    float r2 = float((h >> 10u) & 1023u) / 1023.0f;
    float r3 = float((h >> 20u) & 1023u) / 1023.0f;

    float t = saturate(pProgress);
    float2 corner = float2(vid & 1u, (vid >> 1u) & 1u);
    float2 localPos = (corner - 0.5f) * float2(blkExt);
    float2 blkCenter = float2(blkOrig) + float2(blkExt) * 0.5f;
    float2 disp = float2(0.0f, 0.0f);
    float alpha = 1.0f;

    if (pMode == 0u)
    {
        // Square Shatter: radial explosion + spin + gravity
        float2 norm = (blkCenter / pSourceSize) - 0.5f;
        float delay = r3 * 0.14f;
        float lt = saturate((t - delay) / max(1.0f - delay, 0.1f));
        float angle = (r1 - 0.5f) * 6.0f * lt;
        float ca = cos(angle);
        float sa = sin(angle);
        localPos = float2(localPos.x * ca - localPos.y * sa, localPos.x * sa + localPos.y * ca);
        localPos *= lerp(1.0f, 0.45f, lt);

        float2 vel = norm * (360.0f + r2 * 480.0f) + float2((r1 - 0.5f) * 180.0f, -120.0f - r2 * 160.0f);
        disp = vel * lt + float2(0.0f, 780.0f * lt * lt);
        alpha = saturate(1.0f - lt * 1.15f);
    }
    else
    {
        // Thanos Snap Dissolve: noisy diagonal wave sweeping bottom-right -> top-left with curved wind
        float distBR = (pSourceSize.x - float(blkOrig.x)) + (pSourceSize.y - float(blkOrig.y));
        float startT = distBR / max(pSourceSize.x + pSourceSize.y, 1.0f) * 0.58f;
        startT = clamp(startT + (r1 - 0.5f) * 0.16f, 0.0f, 0.62f);
        float lt = saturate((t - startT) / 0.38f);
        if (lt >= 1.0f) {
            alpha = 0.0f;
        } else if (lt > 0.0f) {
            float nx = r2 * 2.0f - 1.0f;
            float ny = r3 * 2.0f - 1.0f;
            float swirl = (float(blkOrig.y) / max(pSourceSize.y, 1.0f) - 0.5f) * 2.0f;
            float2 wind = float2(pSourceSize.x * 0.45f, -pSourceSize.y * 0.18f + swirl * pSourceSize.y * 0.25f);
            wind += float2(nx * pSourceSize.x * 0.18f, ny * pSourceSize.y * 0.26f);
            float2 curve = float2(ny * pSourceSize.x * 0.32f, -nx * pSourceSize.y * 0.32f);
            disp = wind * lt + curve * lt * lt;
            localPos *= lerp(1.0f, 0.35f, lt);
            alpha = 1.0f - lt;
        }
    }

    float2 dstPx = pSourceOrigin + blkCenter + disp + localPos;
    o.position = float4(
        dstPx.x * (2.0f / pOutputSize.x) - 1.0f,
        1.0f - dstPx.y * (2.0f / pOutputSize.y),
        0.0f, 1.0f);
    o.uv = (float2(blkOrig) + corner * float2(blkExt)) / pSourceSize;
    o.opacity = alpha;
    return o;
}

float4 PSParticle(ParticleVSOut i) : SV_TARGET
{
    clip(i.opacity - 0.005f);
    float4 col = sourceTexture.Sample(linearSampler, i.uv);
    float a = col.a * i.opacity;
    return float4(col.rgb * a, a);
}

// -----------------------------------------------------------------------------
// 4. Full-Window Real-Texture Post Effects: Perlin Dissolve, Retro TV Off,
//    Cyber Glitch, and Pixel Melt
// -----------------------------------------------------------------------------
cbuffer FxConstants : register(b0)
{
    float2 fOutputSize;
    float2 fSourceSize;
    float2 fSourceOrigin;
    float fProgress;
    uint fStyle; // 0 = Perlin Dissolve, 1 = Retro TV Off, 2 = Cyber Glitch, 3 = Pixel Melt
};

struct FxVSOut
{
    float4 position : SV_POSITION;
    float2 uv : TEXCOORD0;
};

FxVSOut VSFx(uint vid : SV_VertexID)
{
    FxVSOut o;
    float2 uv = float2(vid & 1u, (vid >> 1u) & 1u);
    // Allow extra vertical space below for Pixel Melt drips
    float extraH = (fStyle == 3u) ? min(fSourceSize.y * 0.55f, 320.0f) : 0.0f;
    float2 px = fSourceOrigin + uv * float2(fSourceSize.x, fSourceSize.y + extraH);
    o.position = float4(
        px.x * (2.0f / fOutputSize.x) - 1.0f,
        1.0f - px.y * (2.0f / fOutputSize.y),
        0.0f, 1.0f);
    o.uv = float2(uv.x, uv.y * (fSourceSize.y + extraH) / max(fSourceSize.y, 1.0f));
    return o;
}

float FxHash2(int x, int y)
{
    uint h = uint(x) * 73856093u ^ uint(y) * 19349663u;
    return float(h % 10000u) / 10000.0f;
}

float FxValueNoise(float2 p)
{
    int2 c = int2(floor(p));
    float2 f = frac(p);
    f = f * f * (3.0f - 2.0f * f);
    float a = FxHash2(c.x, c.y);
    float b = FxHash2(c.x + 1, c.y);
    float d = FxHash2(c.x, c.y + 1);
    float e = FxHash2(c.x + 1, c.y + 1);
    return lerp(lerp(a, b, f.x), lerp(d, e, f.x), f.y);
}

float FxFbm(float2 p)
{
    float v = 0.0f;
    float amp = 0.5f;
    [unroll]
    for (int k = 0; k < 3; ++k) {
        v += amp * FxValueNoise(p);
        p *= 2.05f;
        amp *= 0.5f;
    }
    return v;
}

float4 PSFx(FxVSOut i) : SV_TARGET
{
    float t = saturate(fProgress);

    if (fStyle == 0u)
    {
        // Perlin Dissolve: 3-octave organic noise erosion of real window pixels
        float2 px = i.uv * fSourceSize;
        float n = FxFbm(px / 110.0f) * 0.85f;
        float localP = (t - n) / 0.16f;
        if (localP >= 1.0f) discard;
        float alpha = (localP <= 0.0f) ? 1.0f : (1.0f - localP);
        float4 col = sourceTexture.Sample(linearSampler, i.uv);
        // Subtle crisp luminous rim right at the dissolving edge
        float edgeGlow = smoothstep(0.0f, 0.35f, localP) * (1.0f - smoothstep(0.35f, 1.0f, localP));
        float3 rgb = col.rgb + float3(0.45f, 0.72f, 1.0f) * (edgeGlow * 0.55f);
        float a = col.a * alpha;
        return float4(rgb * a, a);
    }

    if (fStyle == 1u)
    {
        // Retro TV Off: real texture compresses into bright phosphor line, then central spark
        float2 c = i.uv - 0.5f;
        if (t < 0.58f) {
            float p = t / 0.58f;
            p = p * p * (3.0f - 2.0f * p);
            float scaleY = max(0.004f, 1.0f - p);
            float scaleX = 1.0f + p * 0.06f;
            float2 suv = float2(c.x / scaleX, c.y / scaleY) + 0.5f;
            if (suv.x < 0.0f || suv.x > 1.0f || suv.y < 0.0f || suv.y > 1.0f) discard;
            float4 col = sourceTexture.Sample(linearSampler, suv);
            float3 rgb = lerp(col.rgb, float3(1.0f, 1.0f, 1.0f), p * p * 0.85f);
            return float4(rgb, 1.0f);
        } else {
            float p = (t - 0.58f) / 0.42f;
            float halfW = max(0.005f, 0.53f * (1.0f - p));
            float halfH = max(0.003f, 0.010f * (1.0f - p * 0.5f));
            float dx = abs(c.x) / halfW;
            float dy = abs(c.y) / halfH;
            float spark = saturate(1.0f - max(dx, dy));
            float glow = exp(-length(float2(c.x / halfW, c.y / (halfH * 3.0f))) * 2.2f);
            float a = saturate(max(spark, glow * 0.75f)) * (1.0f - p * 0.9f);
            if (a <= 0.005f) discard;
            return float4(float3(1.0f, 1.0f, 1.0f) * a, a);
        }
    }

    if (fStyle == 2u)
    {
        // Cyber Glitch: horizontal band displacement + true RGB channel split + scanline flicker
        int band = int(floor(i.uv.y * 18.0f));
        int tick = int(floor(t * 28.0f));
        float rnd = FxHash2(band, tick);
        float shift = (rnd - 0.5f) * 0.14f * t;
        if (rnd < t * 0.72f && FxHash2(band + 13, tick + 7) < t) discard;
        float split = (0.008f + 0.032f * t);
        float2 uvR = float2(saturate(i.uv.x + shift - split), i.uv.y);
        float2 uvG = float2(saturate(i.uv.x + shift), i.uv.y);
        float2 uvB = float2(saturate(i.uv.x + shift + split), i.uv.y);
        float r = sourceTexture.Sample(linearSampler, uvR).r;
        float g = sourceTexture.Sample(linearSampler, uvG).g;
        float b = sourceTexture.Sample(linearSampler, uvB).b;
        float scan = (fmod(floor(i.position.y), 3.0f) < 1.0f) ? 0.78f : 1.0f;
        float a = saturate(1.0f - t * 1.05f);
        return float4(float3(r, g, b) * scan * a, a);
    }

    // fStyle == 3u: Pixel Melt — columns drip downward at Perlin-staggered speeds
    int colId = int(floor(i.uv.x * fSourceSize.x / 6.0f));
    float colNoise = FxFbm(float2(float(colId) * 0.15f, 1.7f));
    float speed = 0.55f + colNoise * 1.15f;
    float drop = t * t * speed * 0.95f;
    float srcY = i.uv.y - drop;
    if (srcY < 0.0f || srcY > 1.0f) discard;
    float4 col = sourceTexture.Sample(linearSampler, float2(i.uv.x, srcY));
    float a = saturate(1.0f - t * (0.75f + colNoise * 0.5f));
    return float4(col.rgb * a, a);
}
