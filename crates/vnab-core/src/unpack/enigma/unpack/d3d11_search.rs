//! Windows Direct3D 11 Compute Shader（`cs_5_0`）节密钥盐值 GPU 搜索。
//!
//! 通过系统内置的 `d3d11.dll` 与 `d3dcompiler_47.dll` 动态加载运行，零新增外部依赖，
//! 兼容 NVIDIA / AMD / Intel 显卡；初始化或执行失败时由上层报告原因并回退至多核 CPU。
//! 从 `enigma-rs` GPU 内核移植：4 字节小端盐值 MD5 → 复用前 16 轮固定种子的
//! 240 轮 RC4 KSA（64 路无 Bank 冲突 TGSM）→ aPLib 前缀可行性预筛 → IEEE CRC-32 →
//! 原子收集全部命中候选并在主机端完成全节 CRC-32 与严格 LZ 校验。

use std::ffi::{c_char, c_void};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use libloading::Library;

use super::extract::StoredSection;
use super::search::{SearchHit, UINT32_END, verify};
use crate::Task;
use crate::log::{Cat, Line};

/// 线程组大小：64 路 RC4 状态和前缀共 20 KiB TGSM，小于 FL 11.0 的 32 KiB 上限。
const LANES: u32 = 64;
/// 单次 Dispatch 覆盖 2 Mi 盐值（`32_768` 组 ≤ `D3D11_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION`）。
const BATCH: u64 = 2_097_152;

const D3D_DRIVER_TYPE_HARDWARE: u32 = 1;
const D3D_FEATURE_LEVEL_11_0: u32 = 0xB000;
const D3D11_SDK_VERSION: u32 = 7;

const D3D11_USAGE_DEFAULT: u32 = 0;
const D3D11_USAGE_IMMUTABLE: u32 = 1;
const D3D11_USAGE_STAGING: u32 = 3;

const D3D11_BIND_CONSTANT_BUFFER: u32 = 0x4;
const D3D11_BIND_SHADER_RESOURCE: u32 = 0x8;
const D3D11_BIND_UNORDERED_ACCESS: u32 = 0x80;

const D3D11_CPU_ACCESS_READ: u32 = 0x20000;
const D3D11_RESOURCE_MISC_BUFFER_STRUCTURED: u32 = 0x40;
const D3D11_MAP_READ: u32 = 1;
const D3D11_MAP_FLAG_DO_NOT_WAIT: u32 = 0x100000;
const DXGI_ERROR_WAS_STILL_DRAWING: u32 = 0x887A000A;

const D3D11_SRV_DIMENSION_BUFFER: u32 = 1;
const D3D11_UAV_DIMENSION_BUFFER: u32 = 1;
const DXGI_FORMAT_UNKNOWN: u32 = 0;

const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;

/// `IID_IDXGIDevice` (`54ec77fa-1377-44e6-8c32-88fd5f44c84c`).
#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

static IID_IDXGIDEVICE: Guid = Guid { data1: 0x54ec_77fa, data2: 0x1377, data3: 0x44e6, data4: [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c] };

#[repr(C)]
struct BufferDesc {
    byte_width: u32,
    usage: u32,
    bind_flags: u32,
    cpu_access_flags: u32,
    misc_flags: u32,
    structure_byte_stride: u32,
}

#[repr(C)]
struct SubresourceData {
    sys_mem: *const c_void,
    sys_mem_pitch: u32,
    sys_mem_slice_pitch: u32,
}

#[repr(C)]
struct MappedSubresource {
    data: *mut c_void,
    row_pitch: u32,
    depth_pitch: u32,
}

#[repr(C)]
struct SrvDesc {
    format: u32,
    view_dimension: u32,
    first_element: u32,
    num_elements: u32,
    _pad: [u32; 2],
}

#[repr(C)]
struct UavDesc {
    format: u32,
    view_dimension: u32,
    first_element: u32,
    num_elements: u32,
    flags: u32,
}

#[repr(C)]
struct D3d11Box {
    left: u32,
    top: u32,
    front: u32,
    right: u32,
    bottom: u32,
    back: u32,
}

#[repr(C)]
struct DxgiAdapterDesc {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    adapter_luid_low: u32,
    adapter_luid_high: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchConstants {
    start: u32,
    count: u32,
    packed: u32,
    expected: u32,
    expected_crc: u32,
    compressed: u32,
    _pad0: u32,
    _pad1: u32,
}

/// 持有单个 COM 接口指针并在离开作用域时自动调用 `IUnknown::Release`。
struct ComPtr(*mut c_void);

impl ComPtr {
    fn from_result(hr: i32, raw: *mut c_void, op: &str) -> Result<Self> {
        let value = Self(raw);
        check_hr(hr, op)?;
        ensure!(!value.0.is_null(), "D3D11 {op} returned null interface");
        Ok(value)
    }

    fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    #[inline]
    unsafe fn vtbl(&self) -> *const *const c_void {
        // SAFETY: Caller guarantees `self.0` is a valid non-null COM object whose first word is its vtable pointer.
        unsafe { *(self.0 as *const *const *const c_void) }
    }
}

/// 保证成功 Map 之后的所有退出路径（包括错误与取消）均配对 Unmap。
struct ReadMapping<'a> {
    context: &'a ComPtr,
    buffer: &'a ComPtr,
    data: *const u32,
}

impl Drop for ReadMapping<'_> {
    fn drop(&mut self) {
        // SAFETY: This guard is created only after a successful Map of subresource zero.
        unsafe {
            let unmap: extern "system" fn(*mut c_void, *mut c_void, u32) = std::mem::transmute(*self.context.vtbl().add(15));
            unmap(self.context.as_ptr(), self.buffer.as_ptr(), 0);
        }
    }
}

fn read_buffer(context: &ComPtr, buffer: &ComPtr, count: usize, task: &Task) -> Result<Vec<u32>> {
    // SAFETY: Both COM interfaces belong to this probe; Map/Flush are SDK slots 14/111.
    unsafe {
        let map: extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *mut MappedSubresource) -> i32 = std::mem::transmute(*context.vtbl().add(14));
        let flush: extern "system" fn(*mut c_void) = std::mem::transmute(*context.vtbl().add(111));
        flush(context.as_ptr());
        loop {
            task.check()?;
            let mut mapped = MappedSubresource { data: null_mut(), row_pitch: 0, depth_pitch: 0 };
            let hr = map(context.as_ptr(), buffer.as_ptr(), 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, &raw mut mapped);
            if hr as u32 == DXGI_ERROR_WAS_STILL_DRAWING {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            check_hr(hr, "Map(readback)")?;
            let mapping = ReadMapping { context, buffer, data: mapped.data.cast() };
            ensure!(!mapping.data.is_null(), "D3D11 Map returned null data");
            task.check()?;
            // Callers bound `count` by the staging buffer allocation before mapping it.
            return Ok(std::slice::from_raw_parts(mapping.data, count).to_vec());
        }
    }
}

fn checked_hits(mut hits: Vec<u32>, start: u64, end: u64) -> Result<Vec<u32>> {
    ensure!(hits.iter().all(|&salt| (start..end).contains(&u64::from(salt))), "GPU returned an out-of-range salt");
    hits.sort_unstable();
    ensure!(hits.windows(2).all(|pair| pair[0] != pair[1]), "GPU returned duplicate salt candidates");
    Ok(hits)
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was returned by a successful COM creation/query call; slot 2 is `IUnknown::Release`.
            unsafe {
                let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*self.vtbl().add(2));
                release(self.0);
            }
            self.0 = null_mut();
        }
    }
}

fn check_hr(hr: i32, op: &str) -> Result<()> {
    if hr < 0 {
        bail!("D3D11 {op} failed: HRESULT 0x{:08X}", hr as u32);
    }
    Ok(())
}

type FnD3d11CreateDevice =
    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32, *const u32, u32, u32, *mut *mut c_void, *mut u32, *mut *mut c_void) -> i32;

type FnD3dCompile = unsafe extern "system" fn(
    *const c_void,
    usize,
    *const c_char,
    *const c_void,
    *const c_void,
    *const c_char,
    *const c_char,
    u32,
    u32,
    *mut *mut c_void,
    *mut *mut c_void,
) -> i32;

/// 从 `enigma_rs/src/unpack/gpu_kernel.rs` 移植的 HLSL Compute Shader（`cs_5_0`）。
const SHADER_HLSL: &str = r#"
cbuffer DispatchParams : register(b0) {
    uint g_start;
    uint g_count;
    uint g_packed;
    uint g_expected;
    uint g_expected_crc;
    uint g_compressed;
    uint g_pad0;
    uint g_pad1;
};

StructuredBuffer<uint> g_cipher : register(t0);
StructuredBuffer<uint> g_params : register(t1);
StructuredBuffer<uint> g_crc_table : register(t2);

RWStructuredBuffer<uint> g_hits : register(u0);
RWStructuredBuffer<uint> g_hit_count : register(u1);

// 每线程 64 uint（256 字节）RC4 状态 + 16 uint（64 字节）前缀缓存，按线程号交错排布，32 路 Warp 零 Bank 冲突，总计 20 KiB TGSM。
groupshared uint g_state[4096];
groupshared uint g_prefix[1024];

uint state_read(uint lane, uint index) {
    uint word = (index >> 2) * 64u + lane;
    return (g_state[word] >> ((index & 3u) * 8u)) & 255u;
}

void state_write(uint lane, uint index, uint value) {
    uint word = (index >> 2) * 64u + lane;
    uint shift = (index & 3u) * 8u;
    g_state[word] = (g_state[word] & ~(255u << shift)) | (value << shift);
}

uint rc4_byte(uint lane, uint i, inout uint j, uint cipher_byte) {
    uint a = state_read(lane, i);
    j = (j + a) & 255u;
    uint b = state_read(lane, j);
    state_write(lane, i, b);
    state_write(lane, j, a);
    return cipher_byte ^ state_read(lane, (a + b) & 255u);
}

uint crc_byte(uint crc, uint value) {
    return (crc >> 8) ^ g_crc_table[(crc ^ value) & 255u];
}

uint md5_f(uint b, uint c, uint d) { return (b & c) | (~b & d); }
uint md5_g(uint b, uint c, uint d) { return (d & b) | (~d & c); }
uint md5_h(uint b, uint c, uint d) { return b ^ c ^ d; }
uint md5_i(uint b, uint c, uint d) { return c ^ (b | ~d); }

uint md5_rot(uint x, uint s) { return (x << s) | (x >> (32u - s)); }

uint4 md5_four_bytes(uint salt) {
    uint a = 0x67452301u;
    uint b = 0xefcdab89u;
    uint c = 0x98badcfeu;
    uint d = 0x10325476u;

    a = b + md5_rot(a + md5_f(b, c, d) + salt + 0xd76aa478u, 7u);
    d = a + md5_rot(d + md5_f(a, b, c) + 0x80u + 0xe8c7b756u, 12u);
    c = d + md5_rot(c + md5_f(d, a, b) + 0x242070dbu, 17u);
    b = c + md5_rot(b + md5_f(c, d, a) + 0xc1bdceeeu, 22u);
    a = b + md5_rot(a + md5_f(b, c, d) + 0xf57c0fafu, 7u);
    d = a + md5_rot(d + md5_f(a, b, c) + 0x4787c62au, 12u);
    c = d + md5_rot(c + md5_f(d, a, b) + 0xa8304613u, 17u);
    b = c + md5_rot(b + md5_f(c, d, a) + 0xfd469501u, 22u);
    a = b + md5_rot(a + md5_f(b, c, d) + 0x698098d8u, 7u);
    d = a + md5_rot(d + md5_f(a, b, c) + 0x8b44f7afu, 12u);
    c = d + md5_rot(c + md5_f(d, a, b) + 0xffff5bb1u, 17u);
    b = c + md5_rot(b + md5_f(c, d, a) + 0x895cd7beu, 22u);
    a = b + md5_rot(a + md5_f(b, c, d) + 0x6b901122u, 7u);
    d = a + md5_rot(d + md5_f(a, b, c) + 0xfd987193u, 12u);
    c = d + md5_rot(c + md5_f(d, a, b) + 32u + 0xa679438eu, 17u);
    b = c + md5_rot(b + md5_f(c, d, a) + 0x49b40821u, 22u);

    a = b + md5_rot(a + md5_g(b, c, d) + 0x80u + 0xf61e2562u, 5u);
    d = a + md5_rot(d + md5_g(a, b, c) + 0xc040b340u, 9u);
    c = d + md5_rot(c + md5_g(d, a, b) + 0x265e5a51u, 14u);
    b = c + md5_rot(b + md5_g(c, d, a) + salt + 0xe9b6c7aau, 20u);
    a = b + md5_rot(a + md5_g(b, c, d) + 0xd62f105du, 5u);
    d = a + md5_rot(d + md5_g(a, b, c) + 0x02441453u, 9u);
    c = d + md5_rot(c + md5_g(d, a, b) + 0xd8a1e681u, 14u);
    b = c + md5_rot(b + md5_g(c, d, a) + 0xe7d3fbc8u, 20u);
    a = b + md5_rot(a + md5_g(b, c, d) + 0x21e1cde6u, 5u);
    d = a + md5_rot(d + md5_g(a, b, c) + 32u + 0xc33707d6u, 9u);
    c = d + md5_rot(c + md5_g(d, a, b) + 0xf4d50d87u, 14u);
    b = c + md5_rot(b + md5_g(c, d, a) + 0x455a14edu, 20u);
    a = b + md5_rot(a + md5_g(b, c, d) + 0xa9e3e905u, 5u);
    d = a + md5_rot(d + md5_g(a, b, c) + 0xfcefa3f8u, 9u);
    c = d + md5_rot(c + md5_g(d, a, b) + 0x676f02d9u, 14u);
    b = c + md5_rot(b + md5_g(c, d, a) + 0x8d2a4c8au, 20u);

    a = b + md5_rot(a + md5_h(b, c, d) + 0xfffa3942u, 4u);
    d = a + md5_rot(d + md5_h(a, b, c) + 0x8771f681u, 11u);
    c = d + md5_rot(c + md5_h(d, a, b) + 0x6d9d6122u, 16u);
    b = c + md5_rot(b + md5_h(c, d, a) + 32u + 0xfde5380cu, 23u);
    a = b + md5_rot(a + md5_h(b, c, d) + 0x80u + 0xa4beea44u, 4u);
    d = a + md5_rot(d + md5_h(a, b, c) + 0x4bdecfa9u, 11u);
    c = d + md5_rot(c + md5_h(d, a, b) + 0xf6bb4b60u, 16u);
    b = c + md5_rot(b + md5_h(c, d, a) + 0xbebfbc70u, 23u);
    a = b + md5_rot(a + md5_h(b, c, d) + 0x289b7ec6u, 4u);
    d = a + md5_rot(d + md5_h(a, b, c) + salt + 0xeaa127fau, 11u);
    c = d + md5_rot(c + md5_h(d, a, b) + 0xd4ef3085u, 16u);
    b = c + md5_rot(b + md5_h(c, d, a) + 0x04881d05u, 23u);
    a = b + md5_rot(a + md5_h(b, c, d) + 0xd9d4d039u, 4u);
    d = a + md5_rot(d + md5_h(a, b, c) + 0xe6db99e5u, 11u);
    c = d + md5_rot(c + md5_h(d, a, b) + 0x1fa27cf8u, 16u);
    b = c + md5_rot(b + md5_h(c, d, a) + 0xc4ac5665u, 23u);

    a = b + md5_rot(a + md5_i(b, c, d) + salt + 0xf4292244u, 6u);
    d = a + md5_rot(d + md5_i(a, b, c) + 0x432aff97u, 10u);
    c = d + md5_rot(c + md5_i(d, a, b) + 32u + 0xab9423a7u, 15u);
    b = c + md5_rot(b + md5_i(c, d, a) + 0xfc93a039u, 21u);
    a = b + md5_rot(a + md5_i(b, c, d) + 0x655b59c3u, 6u);
    d = a + md5_rot(d + md5_i(a, b, c) + 0x8f0ccc92u, 10u);
    c = d + md5_rot(c + md5_i(d, a, b) + 0xffeff47du, 15u);
    b = c + md5_rot(b + md5_i(c, d, a) + 0x80u + 0x85845dd1u, 21u);
    a = b + md5_rot(a + md5_i(b, c, d) + 0x6fa87e4fu, 6u);
    d = a + md5_rot(d + md5_i(a, b, c) + 0xfe2ce6e0u, 10u);
    c = d + md5_rot(c + md5_i(d, a, b) + 0xa3014314u, 15u);
    b = c + md5_rot(b + md5_i(c, d, a) + 0x4e0811a1u, 21u);
    a = b + md5_rot(a + md5_i(b, c, d) + 0xf7537e82u, 6u);
    d = a + md5_rot(d + md5_i(a, b, c) + 0xbd3af235u, 10u);
    c = d + md5_rot(c + md5_i(d, a, b) + 0x2ad7d2bbu, 15u);
    b = c + md5_rot(b + md5_i(c, d, a) + 0xeb86d391u, 21u);

    return uint4(a + 0x67452301u, b + 0xefcdab89u, c + 0x98badcfeu, d + 0x10325476u);
}

uint digest_byte(uint4 d, uint idx) {
    uint w = (idx < 4u) ? d.x : ((idx < 8u) ? d.y : ((idx < 12u) ? d.z : d.w));
    return (w >> ((idx & 3u) * 8u)) & 255u;
}

uint prefix_get(uint lane, uint idx) {
    uint word = (idx >> 2) * 64u + lane;
    return (g_prefix[word] >> ((idx & 3u) * 8u)) & 255u;
}

void prefix_set(uint lane, uint idx, uint value) {
    uint word = (idx >> 2) * 64u + lane;
    uint shift = (idx & 3u) * 8u;
    g_prefix[word] = (g_prefix[word] & ~(255u << shift)) | (value << shift);
}

uint pb_byte(uint lane, uint length, inout uint pos, inout uint exhausted) {
    uint value = 0u;
    if (pos < length) {
        value = prefix_get(lane, pos);
        pos += 1u;
    } else {
        exhausted = 1u;
    }
    return value;
}

uint pb_bit(uint lane, uint length, inout uint pos, inout uint bits, inout uint rem, inout uint exhausted) {
    if (rem == 0u) {
        bits = pb_byte(lane, length, pos, exhausted);
        rem = 8u;
    }
    uint value = (bits >> 7) & 1u;
    bits = (bits << 1) & 255u;
    rem -= 1u;
    return value;
}

bool plausible(uint lane, uint length, uint packed, uint expected) {
    uint pos = 1u;
    uint bits = 0u;
    uint rem = 0u;
    uint exhausted = 0u;
    uint size = 1u;
    uint lwm = 2u;
    uint previous = 0u;
    uint status = 0u; // 0=running, 1=accept/inconclusive, 2=reject
    uint mode = 0u;   // 0=token, 1=gamma(code), 2=gamma(rep_len), 3=gamma(match_len)
    uint g_val = 1u;
    uint g_rounds = 0u;
    uint distance = 0u;
    uint valid = 1u;

    [loop]
    for (uint iter = 0u; iter < 1024u && status == 0u; iter += 1u) {
        if (mode == 0u) {
            uint count = 0u;
            uint literal = 0u;
            uint emit = 0u;
            valid = 1u;
            uint b0 = pb_bit(lane, length, pos, bits, rem, exhausted);
            if (b0 == 0u) {
                pb_byte(lane, length, pos, exhausted);
                count = 1u;
                lwm = 2u;
                literal = 1u;
                emit = 1u;
            } else {
                uint b1 = pb_bit(lane, length, pos, bits, rem, exhausted);
                if (b1 == 0u) {
                    g_val = 1u;
                    g_rounds = 0u;
                    mode = 1u;
                } else {
                    uint b2 = pb_bit(lane, length, pos, bits, rem, exhausted);
                    if (b2 == 0u) {
                        uint value = pb_byte(lane, length, pos, exhausted);
                        distance = value >> 1;
                        count = 2u + (value & 1u);
                        if (distance == 0u) {
                            status = (size == expected && pos == packed) ? 1u : 2u;
                        }
                        previous = distance;
                        lwm = 1u;
                        emit = 1u;
                    } else {
                        distance = pb_bit(lane, length, pos, bits, rem, exhausted);
                        distance = (distance << 1) | pb_bit(lane, length, pos, bits, rem, exhausted);
                        distance = (distance << 1) | pb_bit(lane, length, pos, bits, rem, exhausted);
                        distance = (distance << 1) | pb_bit(lane, length, pos, bits, rem, exhausted);
                        count = 1u;
                        literal = (distance == 0u) ? 1u : 0u;
                        lwm = 2u;
                        emit = 1u;
                    }
                }
            }
            if (exhausted != 0u) {
                status = 1u;
            } else if (emit != 0u && status == 0u) {
                if (count > expected - min(size, expected) || (literal == 0u && (distance == 0u || distance > size))) {
                    status = 2u;
                } else {
                    size += count;
                }
            }
        } else {
            g_val = (g_val << 1) | pb_bit(lane, length, pos, bits, rem, exhausted);
            g_rounds += 1u;
            uint cont = pb_bit(lane, length, pos, bits, rem, exhausted);
            if (exhausted != 0u) {
                status = 1u;
            } else if (cont == 0u) {
                if (mode == 1u) {
                    uint code = g_val;
                    if (code < lwm) {
                        status = 2u;
                    } else {
                        uint d = code - lwm;
                        if (d == 0u) {
                            distance = previous;
                            g_val = 1u;
                            g_rounds = 0u;
                            mode = 2u;
                        } else {
                            if (d - 1u > (expected >> 8)) {
                                valid = 0u;
                            }
                            distance = ((d - 1u) << 8) | pb_byte(lane, length, pos, exhausted);
                            if (exhausted != 0u) {
                                status = 1u;
                            } else {
                                g_val = 1u;
                                g_rounds = 0u;
                                mode = 3u;
                            }
                        }
                    }
                } else {
                    uint count = g_val;
                    if (mode == 3u) {
                        if (count > expected) {
                            valid = 0u;
                            count = 0u;
                        }
                        if (distance >= 0x7d00u) count += 1u;
                        if (distance >= 0x500u) count += 1u;
                        if (distance < 0x80u) count += 2u;
                        previous = distance;
                    }
                    lwm = 1u;
                    mode = 0u;
                    if (valid == 0u || count > expected - min(size, expected) || distance == 0u || distance > size) {
                        status = 2u;
                    } else {
                        size += count;
                    }
                }
            } else if (g_rounds >= 31u) {
                status = 1u;
            }
        }
    }
    return status != 2u;
}

[numthreads(64, 1, 1)]
void main(uint3 dtid : SV_DispatchThreadID, uint3 gtid : SV_GroupThreadID) {
    uint at = dtid.x;
    if (at >= g_count) return;

    uint lane = gtid.x;
    uint salt = g_start + at;
    uint4 digest = md5_four_bytes(salt);

    [loop]
    for (uint w = 0u; w < 64u; w += 1u) {
        g_state[w * 64u + lane] = g_params[17u + w];
    }

    uint j = g_params[16u];
    [loop]
    for (uint i = 16u; i < 256u; i += 1u) {
        uint k = i & 31u;
        uint key = (k < 16u) ? g_params[k] : digest_byte(digest, k - 16u);
        uint a = state_read(lane, i);
        j = (j + a + key) & 255u;
        uint b = state_read(lane, j);
        state_write(lane, i, b);
        state_write(lane, j, a);
    }

    uint packed = g_packed;
    uint length = min(packed, 64u);
    uint first = min(length, 8u);

    j = 0u;
    [loop]
    for (uint pos = 0u; pos < first; pos += 1u) {
        uint b = rc4_byte(lane, (pos + 1u) & 255u, j, g_cipher[pos]);
        prefix_set(lane, pos, b);
    }
    [branch]
    if (g_compressed != 0u) {
        [branch]
        if (!plausible(lane, first, packed, g_expected)) {
            return;
        }
    }
    [loop]
    for (uint pos2 = first; pos2 < length; pos2 += 1u) {
        uint b = rc4_byte(lane, (pos2 + 1u) & 255u, j, g_cipher[pos2]);
        prefix_set(lane, pos2, b);
    }
    bool ok = (g_compressed == 0u);
    [branch]
    if (!ok) {
        ok = plausible(lane, length, packed, g_expected);
    }
    [branch]
    if (ok) {
        uint crc = 0xffffffffu;
        [loop]
        for (uint p0 = 0u; p0 < length; p0 += 1u) {
            crc = crc_byte(crc, prefix_get(lane, p0));
        }
        [loop]
        for (uint p1 = length; p1 < packed; p1 += 1u) {
            uint b = rc4_byte(lane, (p1 + 1u) & 255u, j, g_cipher[p1]);
            crc = crc_byte(crc, b);
        }
        if ((crc ^ 0xffffffffu) == g_expected_crc) {
            uint slot = 0u;
            InterlockedAdd(g_hit_count[0], 1u, slot);
            if (slot < g_count) g_hits[slot] = salt;
        }
    }
}
"#;

/// 可复用的 D3D11 GPU 探针会话（析构时自动按正确顺序释放全部 COM 对象与动态库）。
pub(crate) struct D3d11Probe {
    pub adapter_name: String,
    length: u32,
    expected: u32,
    crc: u32,
    compressed: u32,
    // 字段按声明顺序析构：先释放视图/缓冲/着色器/上下文/设备，最后卸载 DLL。
    _srv_cipher: ComPtr,
    _srv_params: ComPtr,
    _srv_crc: ComPtr,
    _uav_hits: ComPtr,
    _uav_count: ComPtr,
    _buf_cipher: ComPtr,
    _buf_params: ComPtr,
    _buf_crc: ComPtr,
    buf_cb: ComPtr,
    buf_hits: ComPtr,
    buf_count: ComPtr,
    buf_zero_count: ComPtr,
    staging_count: ComPtr,
    staging_hits: ComPtr,
    _shader: ComPtr,
    context: ComPtr,
    _device: ComPtr,
    _d3d11: Library,
    _d3dcompiler: Library,
}

impl D3d11Probe {
    pub(crate) fn new(section: &StoredSection) -> Result<Self> {
        ensure!(!section.ciphertext.is_empty(), "empty GPU probe");
        ensure!(
            section.descriptor.flags & 8 != 0 && section.ciphertext.len() == section.descriptor.packed_size,
            "GPU probe requires an RC4 section with matching stored length"
        );
        ensure!(section.descriptor.expanded_size > 0, "empty expanded section");

        use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WindowsLibrary};
        // SAFETY: Restrict both DLLs and their dependencies to the Windows system directory.
        let d3d11: Library = unsafe { WindowsLibrary::load_with_flags("d3d11.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }.context("d3d11.dll unavailable")?.into();
        // SAFETY: The shader compiler is also loaded only from the Windows system directory.
        let d3dcompiler: Library =
            unsafe { WindowsLibrary::load_with_flags("d3dcompiler_47.dll", LOAD_LIBRARY_SEARCH_SYSTEM32) }.context("d3dcompiler_47.dll unavailable")?.into();

        let (device, context) = Self::create_device(&d3d11)?;
        let adapter_name = Self::query_adapter_name(&device).unwrap_or_else(|| "Direct3D 11 GPU".to_owned());
        let bytecode = Self::compile_shader(&d3dcompiler)?;
        let shader = Self::create_compute_shader(&device, &bytecode)?;

        // 构造输入数据：密文字节、前 16 轮预计算 RC4 参数、IEEE CRC-32 表
        u32::try_from(section.ciphertext.len().checked_mul(4).context("GPU ciphertext buffer size overflow")?)?;
        let mut cipher_u32 = Vec::new();
        cipher_u32.try_reserve_exact(section.ciphertext.len()).context("GPU ciphertext upload allocation failed")?;
        cipher_u32.extend(section.ciphertext.iter().map(|&b| u32::from(b)));
        let seed = section.descriptor.seed;
        let mut initial: [u32; 256] = std::array::from_fn(|i| i as u32);
        let mut j = 0u32;
        for i in 0..16usize {
            j = (j + initial[i] + u32::from(seed[i])) & 255;
            initial.swap(i, j as usize);
        }
        let mut params = Vec::with_capacity(81);
        for &b in &seed {
            params.push(u32::from(b));
        }
        params.push(j);
        for chunk in initial.as_chunks::<4>().0 {
            params.push(chunk[0] | (chunk[1] << 8) | (chunk[2] << 16) | (chunk[3] << 24));
        }
        let crc_table: Vec<u32> = (0..256u32)
            .map(|mut c| {
                for _ in 0..8 {
                    c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1));
                }
                c
            })
            .collect();

        let buf_cipher = Self::create_structured_srv_buf(&device, &cipher_u32)?;
        let buf_params = Self::create_structured_srv_buf(&device, &params)?;
        let buf_crc = Self::create_structured_srv_buf(&device, &crc_table)?;
        let srv_cipher = Self::create_srv(&device, &buf_cipher, cipher_u32.len() as u32)?;
        let srv_params = Self::create_srv(&device, &buf_params, params.len() as u32)?;
        let srv_crc = Self::create_srv(&device, &buf_crc, crc_table.len() as u32)?;

        let buf_cb = Self::create_buffer(
            &device,
            &BufferDesc {
                byte_width: std::mem::size_of::<DispatchConstants>() as u32,
                usage: D3D11_USAGE_DEFAULT,
                bind_flags: D3D11_BIND_CONSTANT_BUFFER,
                cpu_access_flags: 0,
                misc_flags: 0,
                structure_byte_stride: 0,
            },
            None,
        )?;
        let buf_hits = Self::create_buffer(
            &device,
            &BufferDesc {
                byte_width: (BATCH as u32) * 4,
                usage: D3D11_USAGE_DEFAULT,
                bind_flags: D3D11_BIND_UNORDERED_ACCESS,
                cpu_access_flags: 0,
                misc_flags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
                structure_byte_stride: 4,
            },
            None,
        )?;
        let buf_count = Self::create_buffer(
            &device,
            &BufferDesc {
                byte_width: 4,
                usage: D3D11_USAGE_DEFAULT,
                bind_flags: D3D11_BIND_UNORDERED_ACCESS,
                cpu_access_flags: 0,
                misc_flags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
                structure_byte_stride: 4,
            },
            None,
        )?;
        let zero_u32 = [0u32; 1];
        let buf_zero_count = Self::create_buffer(
            &device,
            &BufferDesc {
                byte_width: 4,
                usage: D3D11_USAGE_IMMUTABLE,
                bind_flags: D3D11_BIND_SHADER_RESOURCE,
                cpu_access_flags: 0,
                misc_flags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
                structure_byte_stride: 4,
            },
            Some(zero_u32.as_ptr().cast()),
        )?;
        let staging_count = Self::create_buffer(
            &device,
            &BufferDesc {
                byte_width: 4,
                usage: D3D11_USAGE_STAGING,
                bind_flags: 0,
                cpu_access_flags: D3D11_CPU_ACCESS_READ,
                misc_flags: 0,
                structure_byte_stride: 0,
            },
            None,
        )?;
        let staging_hits = Self::create_buffer(
            &device,
            &BufferDesc {
                byte_width: (BATCH as u32) * 4,
                usage: D3D11_USAGE_STAGING,
                bind_flags: 0,
                cpu_access_flags: D3D11_CPU_ACCESS_READ,
                misc_flags: 0,
                structure_byte_stride: 0,
            },
            None,
        )?;
        let uav_hits = Self::create_uav(&device, &buf_hits, BATCH as u32)?;
        let uav_count = Self::create_uav(&device, &buf_count, 1)?;

        // 一次性绑定只读资源、UAV 与 Compute Shader
        // SAFETY: All COM interfaces are valid and owned by `self` for the entire probe lifetime.
        unsafe {
            let vtbl = context.vtbl();
            let cs_set_shader: extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32) = std::mem::transmute(*vtbl.add(69));
            let cs_set_srvs: extern "system" fn(*mut c_void, u32, u32, *const *mut c_void) = std::mem::transmute(*vtbl.add(67));
            let cs_set_uavs: extern "system" fn(*mut c_void, u32, u32, *const *mut c_void, *const u32) = std::mem::transmute(*vtbl.add(68));
            let cs_set_cbs: extern "system" fn(*mut c_void, u32, u32, *const *mut c_void) = std::mem::transmute(*vtbl.add(71));

            cs_set_shader(context.as_ptr(), shader.as_ptr(), null(), 0);
            let srvs = [srv_cipher.as_ptr(), srv_params.as_ptr(), srv_crc.as_ptr()];
            cs_set_srvs(context.as_ptr(), 0, 3, srvs.as_ptr());
            let uavs = [uav_hits.as_ptr(), uav_count.as_ptr()];
            let init_counts = [0xFFFF_FFFFu32, 0xFFFF_FFFFu32];
            cs_set_uavs(context.as_ptr(), 0, 2, uavs.as_ptr(), init_counts.as_ptr());
            let cbs = [buf_cb.as_ptr()];
            cs_set_cbs(context.as_ptr(), 0, 1, cbs.as_ptr());
        }

        Ok(Self {
            adapter_name,
            length: u32::try_from(cipher_u32.len())?,
            expected: u32::try_from(section.descriptor.expanded_size)?,
            crc: section.descriptor.crc32,
            compressed: section.descriptor.flags & 1,
            _srv_cipher: srv_cipher,
            _srv_params: srv_params,
            _srv_crc: srv_crc,
            _uav_hits: uav_hits,
            _uav_count: uav_count,
            _buf_cipher: buf_cipher,
            _buf_params: buf_params,
            _buf_crc: buf_crc,
            buf_cb,
            buf_hits,
            buf_count,
            buf_zero_count,
            staging_count,
            staging_hits,
            _shader: shader,
            context,
            _device: device,
            _d3d11: d3d11,
            _d3dcompiler: d3dcompiler,
        })
    }

    fn create_device(d3d11: &Library) -> Result<(ComPtr, ComPtr)> {
        // SAFETY: Resolving `D3D11CreateDevice` from `d3d11.dll` with the official Win32 signature.
        let func: libloading::Symbol<'_, FnD3d11CreateDevice> = unsafe { d3d11.get(b"D3D11CreateDevice\0") }.context("D3D11CreateDevice symbol missing")?;
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device: *mut c_void = null_mut();
        let mut context: *mut c_void = null_mut();
        let mut chosen = 0u32;
        // SAFETY: Valid pointers and standard D3D11 hardware device creation flags.
        let hr = unsafe {
            func(null_mut(), D3D_DRIVER_TYPE_HARDWARE, null_mut(), 0, levels.as_ptr(), 1, D3D11_SDK_VERSION, &raw mut device, &raw mut chosen, &raw mut context)
        };
        let device = ComPtr(device);
        let context = ComPtr(context);
        check_hr(hr, "D3D11CreateDevice")?;
        ensure!(!device.0.is_null() && !context.0.is_null(), "D3D11CreateDevice returned null interface");
        Ok((device, context))
    }

    fn query_adapter_name(device: &ComPtr) -> Option<String> {
        let mut dxgi_dev_raw: *mut c_void = null_mut();
        // SAFETY: Slot 0 of `ID3D11Device` is `IUnknown::QueryInterface`.
        let hr = unsafe {
            let qi: extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32 = std::mem::transmute(*device.vtbl());
            qi(device.as_ptr(), &raw const IID_IDXGIDEVICE, &raw mut dxgi_dev_raw)
        };
        let dxgi_dev = ComPtr::from_result(hr, dxgi_dev_raw, "QueryInterface(IDXGIDevice)").ok()?;
        let mut adapter_raw: *mut c_void = null_mut();
        // SAFETY: Slot 7 of `IDXGIDevice` is `GetAdapter`.
        let hr = unsafe {
            let get_adapter: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 = std::mem::transmute(*dxgi_dev.vtbl().add(7));
            get_adapter(dxgi_dev.as_ptr(), &raw mut adapter_raw)
        };
        let adapter = ComPtr::from_result(hr, adapter_raw, "GetAdapter").ok()?;
        // SAFETY: `DxgiAdapterDesc` is a plain-old-data C struct where all-zero bytes are valid.
        let mut desc: DxgiAdapterDesc = unsafe { std::mem::zeroed() };
        // SAFETY: Slot 8 of `IDXGIAdapter` is `GetDesc`.
        let hr = unsafe {
            let get_desc: extern "system" fn(*mut c_void, *mut DxgiAdapterDesc) -> i32 = std::mem::transmute(*adapter.vtbl().add(8));
            get_desc(adapter.as_ptr(), &raw mut desc)
        };
        if hr < 0 {
            return None;
        }
        let end = desc.description.iter().position(|&c| c == 0).unwrap_or(desc.description.len());
        let name = String::from_utf16_lossy(&desc.description[..end]).trim().to_owned();
        (!name.is_empty()).then_some(name)
    }

    fn compile_shader(d3dcompiler: &Library) -> Result<Vec<u8>> {
        // SAFETY: Resolving `D3DCompile` from `d3dcompiler_47.dll` with the official signature.
        let compile: libloading::Symbol<'_, FnD3dCompile> = unsafe { d3dcompiler.get(b"D3DCompile\0") }.context("D3DCompile symbol missing")?;
        let mut code_raw: *mut c_void = null_mut();
        let mut err_raw: *mut c_void = null_mut();
        let src = SHADER_HLSL.as_bytes();
        // SAFETY: `src`, entry point, and target profile are valid static buffers/NUL-terminated strings.
        let hr = unsafe {
            compile(
                src.as_ptr().cast(),
                src.len(),
                c"enigma_salt.hlsl".as_ptr(),
                null(),
                null(),
                c"main".as_ptr(),
                c"cs_5_0".as_ptr(),
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &raw mut code_raw,
                &raw mut err_raw,
            )
        };
        let code_blob = ComPtr(code_raw);
        let err_blob = if err_raw.is_null() { None } else { Some(ComPtr(err_raw)) };
        if hr < 0 || code_raw.is_null() {
            let msg = err_blob
                .and_then(|b| {
                    // SAFETY: ID3DBlob bounds the diagnostic data; it need not be NUL-terminated.
                    unsafe {
                        let get_ptr: extern "system" fn(*mut c_void) -> *const u8 = std::mem::transmute(*b.vtbl().add(3));
                        let get_size: extern "system" fn(*mut c_void) -> usize = std::mem::transmute(*b.vtbl().add(4));
                        let ptr = get_ptr(b.as_ptr());
                        let len = get_size(b.as_ptr());
                        if ptr.is_null() || len == 0 {
                            return None;
                        }
                        let bytes = std::slice::from_raw_parts(ptr, len);
                        Some(String::from_utf8_lossy(bytes.strip_suffix(&[0]).unwrap_or(bytes)).into_owned())
                    }
                })
                .unwrap_or_else(|| format!("HRESULT 0x{:08X}", hr as u32));
            bail!("HLSL cs_5_0 compile failed: {msg}");
        }
        // SAFETY: `ID3DBlob` slot 3 is `GetBufferPointer`, slot 4 is `GetBufferSize`.
        let bytes = unsafe {
            let get_ptr: extern "system" fn(*mut c_void) -> *const u8 = std::mem::transmute(*code_blob.vtbl().add(3));
            let get_size: extern "system" fn(*mut c_void) -> usize = std::mem::transmute(*code_blob.vtbl().add(4));
            let ptr = get_ptr(code_blob.as_ptr());
            let len = get_size(code_blob.as_ptr());
            ensure!(!ptr.is_null() && len > 0, "empty compiled shader blob");
            std::slice::from_raw_parts(ptr, len).to_vec()
        };
        Ok(bytes)
    }

    fn create_compute_shader(device: &ComPtr, bytecode: &[u8]) -> Result<ComPtr> {
        let mut shader: *mut c_void = null_mut();
        // SAFETY: Slot 18 of `ID3D11Device` is `CreateComputeShader`.
        let hr = unsafe {
            let create: extern "system" fn(*mut c_void, *const c_void, usize, *mut c_void, *mut *mut c_void) -> i32 =
                std::mem::transmute(*device.vtbl().add(18));
            create(device.as_ptr(), bytecode.as_ptr().cast(), bytecode.len(), null_mut(), &raw mut shader)
        };
        ComPtr::from_result(hr, shader, "CreateComputeShader")
    }

    fn create_buffer(device: &ComPtr, desc: &BufferDesc, init: Option<*const c_void>) -> Result<ComPtr> {
        let sub = init.map(|p| SubresourceData { sys_mem: p, sys_mem_pitch: 0, sys_mem_slice_pitch: 0 });
        let sub_ptr = sub.as_ref().map_or(null(), |s| s as *const SubresourceData);
        let mut buf: *mut c_void = null_mut();
        // SAFETY: Slot 3 of `ID3D11Device` is `CreateBuffer`.
        let hr = unsafe {
            let create: extern "system" fn(*mut c_void, *const BufferDesc, *const SubresourceData, *mut *mut c_void) -> i32 =
                std::mem::transmute(*device.vtbl().add(3));
            create(device.as_ptr(), desc, sub_ptr, &raw mut buf)
        };
        ComPtr::from_result(hr, buf, "CreateBuffer")
    }

    fn create_structured_srv_buf(device: &ComPtr, data: &[u32]) -> Result<ComPtr> {
        let byte_width = u32::try_from(data.len().checked_mul(4).context("SRV buffer size overflow")?)?;
        Self::create_buffer(
            device,
            &BufferDesc {
                byte_width,
                usage: D3D11_USAGE_IMMUTABLE,
                bind_flags: D3D11_BIND_SHADER_RESOURCE,
                cpu_access_flags: 0,
                misc_flags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED,
                structure_byte_stride: 4,
            },
            Some(data.as_ptr().cast()),
        )
    }

    fn create_srv(device: &ComPtr, buf: &ComPtr, num_elements: u32) -> Result<ComPtr> {
        let desc = SrvDesc { format: DXGI_FORMAT_UNKNOWN, view_dimension: D3D11_SRV_DIMENSION_BUFFER, first_element: 0, num_elements, _pad: [0; 2] };
        let mut srv: *mut c_void = null_mut();
        // SAFETY: Slot 7 of `ID3D11Device` is `CreateShaderResourceView`.
        let hr = unsafe {
            let create: extern "system" fn(*mut c_void, *mut c_void, *const SrvDesc, *mut *mut c_void) -> i32 = std::mem::transmute(*device.vtbl().add(7));
            create(device.as_ptr(), buf.as_ptr(), &raw const desc, &raw mut srv)
        };
        ComPtr::from_result(hr, srv, "CreateShaderResourceView")
    }

    fn create_uav(device: &ComPtr, buf: &ComPtr, num_elements: u32) -> Result<ComPtr> {
        let desc = UavDesc { format: DXGI_FORMAT_UNKNOWN, view_dimension: D3D11_UAV_DIMENSION_BUFFER, first_element: 0, num_elements, flags: 0 };
        let mut uav: *mut c_void = null_mut();
        // SAFETY: Slot 8 of `ID3D11Device` is `CreateUnorderedAccessView`.
        let hr = unsafe {
            let create: extern "system" fn(*mut c_void, *mut c_void, *const UavDesc, *mut *mut c_void) -> i32 = std::mem::transmute(*device.vtbl().add(8));
            create(device.as_ptr(), buf.as_ptr(), &raw const desc, &raw mut uav)
        };
        ComPtr::from_result(hr, uav, "CreateUnorderedAccessView")
    }

    #[cfg(test)]
    pub(crate) fn scan(&mut self, start: u64, end: u64) -> Result<Vec<u32>> {
        self.scan_with_task(start, end, &Task::silent())
    }

    /// 扫描 `[start, end)` 并保留所有命中；回读等待期间仍能响应取消。
    fn scan_with_task(&mut self, start: u64, end: u64, task: &Task) -> Result<Vec<u32>> {
        task.check()?;
        ensure!(start < end && end <= UINT32_END && end - start <= BATCH, "invalid GPU batch");
        let count = (end - start) as u32;
        let groups = count.div_ceil(LANES);
        let cbuf = DispatchConstants {
            start: start as u32,
            count,
            packed: self.length,
            expected: self.expected,
            expected_crc: self.crc,
            compressed: self.compressed,
            _pad0: 0,
            _pad1: 0,
        };

        // SAFETY: All device context vtable slots verified against Windows SDK `d3d11.h`
        // (41=Dispatch, 46=CopySubresourceRegion, 47=CopyResource, 48=UpdateSubresource).
        unsafe {
            let vtbl = self.context.vtbl();
            let copy_resource: extern "system" fn(*mut c_void, *mut c_void, *mut c_void) = std::mem::transmute(*vtbl.add(47));
            let copy_region: extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, u32, *mut c_void, u32, *const D3d11Box) =
                std::mem::transmute(*vtbl.add(46));
            let update_subresource: extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void, *const c_void, u32, u32) =
                std::mem::transmute(*vtbl.add(48));
            let dispatch: extern "system" fn(*mut c_void, u32, u32, u32) = std::mem::transmute(*vtbl.add(41));

            // 清零命中计数、更新常量缓冲并派发计算着色器
            copy_resource(self.context.as_ptr(), self.buf_count.as_ptr(), self.buf_zero_count.as_ptr());
            update_subresource(self.context.as_ptr(), self.buf_cb.as_ptr(), 0, null(), (&raw const cbuf).cast(), 0, 0);
            dispatch(self.context.as_ptr(), groups, 1, 1);

            // 仅回读 4 字节计数；无命中时零额外传输
            copy_resource(self.context.as_ptr(), self.staging_count.as_ptr(), self.buf_count.as_ptr());
            let hit_count = read_buffer(&self.context, &self.staging_count, 1, task)?[0];
            ensure!(hit_count <= count, "GPU candidate count exceeds dispatched salts: {hit_count} > {count}");

            if hit_count == 0 {
                return Ok(Vec::new());
            }
            let n = hit_count as usize;
            let src_box = D3d11Box { left: 0, top: 0, front: 0, right: (n as u32) * 4, bottom: 1, back: 1 };
            copy_region(self.context.as_ptr(), self.staging_hits.as_ptr(), 0, 0, 0, 0, self.buf_hits.as_ptr(), 0, &raw const src_box);
            let hits = read_buffer(&self.context, &self.staging_hits, n, task)?;
            checked_hits(hits, start, end)
        }
    }
}

pub fn search(sections: &[StoredSection], screen: &StoredSection, task: &Task) -> Result<Option<SearchHit>> {
    task.check()?;
    let mut probe = D3d11Probe::new(screen)?;
    task.check()?;
    let backend = format!("Direct3D 11 GPU ({})", probe.adapter_name);
    task.put(
        Line::info(
            Cat::Key,
            trf!(
                "启动节密钥盐值搜索：{backend} · 探针节 #{}（{} B）",
                "Starting section salt search: {backend} · probe section #{} ({} B)",
                screen.descriptor.index,
                screen.ciphertext.len()
            ),
        )
        .value("0x00000000..0xFFFFFFFF"),
    );

    let started = Instant::now();
    task.stage(tr!("搜索 Enigma 节密钥盐值（GPU）", "Searching Enigma section salt (GPU)"), UINT32_END);

    let mut checked = 0u64;
    let mut last_detail = Instant::now();
    // 先按探针长度限制首次派发，再按实际耗时调整；长探针不能一开始便派发 2 Mi 条 RC4 流。
    let mut batch = (16_777_216u64 / (u64::from(probe.length) + 512)).clamp(u64::from(LANES), BATCH);
    while checked < UINT32_END {
        task.check()?;
        let start = checked;
        let end = (start + batch).min(UINT32_END);
        let batch_started = Instant::now();
        let hits = probe.scan_with_task(start, end, task)?;
        task.check()?;
        let elapsed = batch_started.elapsed().as_secs_f64().max(0.001);
        // 每批目标约 100 ms；增长至多两倍，避免偶然的短批次把下一批放大过多。
        batch = ((batch as f64 * (0.1 / elapsed).clamp(0.25, 2.0)) as u64).clamp(u64::from(LANES), BATCH);
        checked += end - start;
        task.advance(end - start);
        if last_detail.elapsed().as_millis() >= 150 {
            let secs = started.elapsed().as_secs_f64().max(1e-3);
            let mps = checked as f64 / secs / 1_000_000.0;
            task.detail(format!("{mps:.1} M/s"));
            last_detail = Instant::now();
        }
        for salt in hits {
            task.check()?;
            let result = verify(sections, Some(salt), task);
            task.check()?;
            if result.is_ok() {
                return Ok(Some(SearchHit { salt, backend, elapsed_secs: started.elapsed().as_secs_f64(), checked }));
            }
        }
    }
    task.check()?;
    Ok(None)
}

#[cfg(test)]
#[path = "../../../../test/enigma/d3d11_search.rs"]
mod tests;
