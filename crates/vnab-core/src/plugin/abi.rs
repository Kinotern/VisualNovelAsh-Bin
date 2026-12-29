//! 宿主可执行文件与插件 DLL 之间的 C ABI 边界。
//!
//! 双方各暴露一张函数表（[`Api`]）：`call` 接收 [`Call`]（方法编号、目标句柄、MessagePack 消息与
//! 原始字节 blob）并填充 [`Reply`]；`free` 释放对应应答内存。除此之外无任何 Rust 对象或对方分配器
//! 内存跨边界传递。宿主与插件同步构建发布：凡方法或消息结构变动均递增 [`ABI`]，版本不符时加载即拒绝
//! 并说明原因，不提供旧版回退兼容。

use std::any::Any;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::browse::Audio;
use crate::task::{Cancelled, ItemError, is_cancelled};

/// 插件 ABI 版本号：每次方法或消息变更均递增，版本不符的插件拒绝加载。
pub const ABI: u32 = 21;
/// 插件 DLL 导出的 C 入口符号名。
pub const ENTRY: &[u8] = b"vnab_plugin\0";

/// 借用的只读字节切片（C ABI 布局）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Slice {
    pub ptr: *const u8,
    pub len: usize,
}

impl Slice {
    #[must_use]
    pub fn new(b: &[u8]) -> Self {
        Self { ptr: b.as_ptr(), len: b.len() }
    }

    /// # Safety
    /// 底层内存必须在生命周期 `'a` 内持续有效。
    unsafe fn get<'a>(self) -> &'a [u8] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        // SAFETY: promised by the caller.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// 单次跨边界调用请求。
#[repr(C)]
pub struct Call {
    pub method: u32,
    /// 调用方当前界面语言：1 表示中文，0 表示英文。
    pub zh: u32,
    /// 本次调用汇报进度的宿主任务编号（0 表示无任务）。
    pub task: u64,
    /// 方法所属对象句柄（0 表示引擎本身）。
    pub target: u64,
    /// 插件实例编号（用于插件回调宿主时定位来源）。
    pub peer: u64,
    pub data: Slice,
    pub blobs: *const Slice,
    pub blob_count: usize,
}

/// 调用应答；使用完毕后由对端 [`Api::free`] 释放。
#[repr(C)]
pub struct Reply {
    pub data: Slice,
    pub blobs: *const Slice,
    pub blob_count: usize,
    pub owner: *mut c_void,
}

impl Reply {
    #[must_use]
    pub fn empty() -> Self {
        Self { data: Slice { ptr: std::ptr::null(), len: 0 }, blobs: std::ptr::null(), blob_count: 0, owner: std::ptr::null_mut() }
    }
}

/// 单侧暴露的 C ABI 函数表。
#[repr(C)]
pub struct Api {
    /// 结构体字节大小（加载端要求严格等于 `size_of::<Api>()`）。
    pub size: u32,
    pub abi: u32,
    pub call: unsafe extern "C" fn(*const Call, *mut Reply),
    pub free: unsafe extern "C" fn(*mut c_void),
}

/// `vnab_plugin` 入口函数签名：接收宿主函数表与插件编号，返回插件函数表。
pub type Entry = unsafe extern "C" fn(*const Api, u64) -> *const Api;

/// 随消息旁路传输的原始字节 blob（避免拷入 MessagePack 负载）。
pub enum Blob {
    Bytes(Vec<u8>),
    Shared(Arc<Vec<u8>>),
    /// 音频的单声道采样数据。
    Samples(Arc<Audio>, usize),
    MeshVertices(Arc<crate::browse::mesh::Mesh>),
    MeshFaces(Arc<crate::browse::mesh::Mesh>),
    MeshTexture(Arc<crate::browse::mesh::Mesh>, usize),
}

impl Blob {
    /// 以原始字节视图访问数据（音频采样直接按内存表示读取）。
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the slice points into this blob.
        unsafe { self.slice().get() }
    }

    fn slice(&self) -> Slice {
        match self {
            Blob::Bytes(b) => Slice::new(b),
            Blob::Shared(b) => Slice::new(b),
            Blob::MeshTexture(m, n) => Slice::new(m.textures.get(*n).map(|t| t.rgba.as_slice()).unwrap_or_default()),
            Blob::MeshVertices(m) => Slice { ptr: m.vertices.as_ptr().cast(), len: std::mem::size_of_val(m.vertices.as_slice()) },
            Blob::MeshFaces(m) => Slice { ptr: m.faces.as_ptr().cast(), len: std::mem::size_of_val(m.faces.as_slice()) },
            Blob::Samples(a, n) => {
                // 声道必然存在：已由唯一发送入口 `Out::with` 校验。
                let c = a.channels.get(*n).map(Vec::as_slice).unwrap_or_default();
                Slice { ptr: c.as_ptr().cast(), len: std::mem::size_of_val(c) }
            }
        }
    }
}

/// 单个方法处理器的返回值（消息负载 + 旁路 blob）。
#[derive(Default)]
pub struct Out {
    data: Vec<u8>,
    blobs: Vec<Blob>,
}

impl Out {
    pub fn of<T: Serialize>(v: &T) -> Result<Self> {
        Self::with(v, Vec::new())
    }

    pub fn with<T: Serialize>(v: &T, blobs: Vec<Blob>) -> Result<Self> {
        for b in &blobs {
            if let Blob::Samples(a, n) = b {
                anyhow::ensure!(*n < a.channels.len(), "sound channel {n} of {}", a.channels.len());
            }
            if let Blob::MeshTexture(m, n) = b {
                anyhow::ensure!(*n < m.textures.len(), "mesh texture index");
            }
        }
        Ok(Self { data: rmp_serde::to_vec_named(v)?, blobs })
    }
}

/// 可序列化的错误链。
#[derive(Serialize, Deserialize)]
struct Fault {
    /// 按从外到内顺序排列的错误消息。
    chain: Vec<String>,
    cancelled: bool,
}

impl Fault {
    fn of(e: &anyhow::Error) -> Self {
        Self { chain: e.chain().map(ToString::to_string).collect(), cancelled: is_cancelled(e) }
    }

    fn into_error(self) -> anyhow::Error {
        let mut causes = self.chain.into_iter().rev();
        let first = causes.next().unwrap_or_default();
        let root = if self.cancelled { anyhow::Error::from(Cancelled) } else { anyhow!(first) };
        causes.fold(root, anyhow::Error::context)
    }
}

/// 所有应答的公共头部：承载错误或收集到的单项失败；编码为长度前缀后接正文消息。
#[derive(Serialize, Deserialize)]
struct Head {
    fault: Option<Fault>,
    failed: Vec<ItemError>,
}

/// 应答缓冲区的所有权包装，由 `free` 统一释放。
struct Owned {
    data: Vec<u8>,
    _blobs: Vec<Blob>,
    slices: Vec<Slice>,
}

/// 已解包的入站调用视图。
pub struct In<'a> {
    pub method: u32,
    pub task: u64,
    pub target: u64,
    pub peer: u64,
    pub zh: bool,
    data: &'a [u8],
    blobs: Vec<&'a [u8]>,
}

impl<'a> In<'a> {
    /// 构造入站调用对象（供方法处理器单元测试使用）。
    #[cfg(test)]
    pub fn arrived(method: u32, task: u64, data: &'a [u8]) -> Self {
        Self { method, task, target: 0, peer: 0, zh: true, data, blobs: Vec::new() }
    }

    pub fn args<T: DeserializeOwned>(&self) -> Result<T> {
        rmp_serde::from_slice(self.data).context("bad plugin message")
    }

    pub fn blob(&self, i: u32) -> Result<&[u8]> {
        self.blobs.get(i as usize).copied().context("missing plugin blob")
    }
}

/// 执行单次入站调用并捕获 panic 转为错误；`f` 同时返回其任务收集的单项失败。
///
/// # Safety
/// `call` 与 `out` 指针在本次调用期间必须有效。
pub unsafe fn serve(call: *const Call, out: *mut Reply, f: impl FnOnce(&In<'_>, &mut Vec<ItemError>) -> Result<Out>) {
    // SAFETY: promised by the caller.
    let c = unsafe { &*call };
    // SAFETY: the caller keeps its message alive until `call` returns.
    let input = unsafe {
        let list = if c.blobs.is_null() { &[][..] } else { std::slice::from_raw_parts(c.blobs, c.blob_count) };
        In { method: c.method, task: c.task, target: c.target, peer: c.peer, zh: c.zh != 0, data: c.data.get(), blobs: list.iter().map(|s| s.get()).collect() }
    };
    let mut failed = Vec::new();
    let result = catch_unwind(AssertUnwindSafe(|| f(&input, &mut failed))).unwrap_or_else(|p| Err(anyhow!("{}", panic_text(p.as_ref()))));
    let (fault, body) = match result {
        Ok(o) => (None, o),
        Err(e) => (Some(Fault::of(&e)), Out::default()),
    };
    let (head_len, head, body_data, body_blobs) = match rmp_serde::to_vec_named(&Head { fault, failed }).and_then(|h| {
        u32::try_from(h.len()).map(|len| (len, h)).map_err(|_| rmp_serde::encode::Error::Syntax("plugin reply header exceeds u32::MAX".to_owned()))
    }) {
        Ok((len, h)) => (len, h, body.data, body.blobs),
        Err(e) => {
            let err_head =
                Head { fault: Some(Fault { chain: vec![format!("failed to encode plugin reply header: {e}")], cancelled: false }), failed: Vec::new() };
            let (len, h) =
                rmp_serde::to_vec_named(&err_head).ok().and_then(|h| u32::try_from(h.len()).ok().map(|len| (len, h))).unwrap_or_else(|| (0, Vec::new()));
            (len, h, Vec::new(), Vec::new())
        }
    };
    let mut data = head_len.to_le_bytes().to_vec();
    data.extend(head);
    data.extend(body_data);
    let slices = body_blobs.iter().map(Blob::slice).collect();
    let owned = Box::new(Owned { data, _blobs: body_blobs, slices });
    let reply = Reply { data: Slice::new(&owned.data), blobs: owned.slices.as_ptr(), blob_count: owned.slices.len(), owner: std::ptr::null_mut() };
    // SAFETY: `out` is valid; the box is given back in `free`.
    unsafe { out.write(Reply { owner: Box::into_raw(owned).cast(), ..reply }) };
}

fn panic_text(p: &(dyn Any + Send)) -> String {
    let text = p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
    trf!("插件内部出错（panic）：{text}", "internal plugin error (panic): {text}")
}

/// 释放本侧 [`serve`] 分配的应答内存。
///
/// # Safety
/// `owner` 必须来自本侧生成的应答，且只能释放一次。
pub unsafe extern "C" fn free(owner: *mut c_void) {
    if !owner.is_null() {
        // SAFETY: made by `Box::into_raw` in `serve`.
        drop(unsafe { Box::from_raw(owner.cast::<Owned>()) });
    }
}

/// 指向对端函数表的句柄。
#[derive(Clone, Copy)]
pub struct Remote(&'static Api);

// SAFETY: the table is immutable and its functions may be called from any thread.
unsafe impl Send for Remote {}
// SAFETY: as above.
unsafe impl Sync for Remote {}

/// 收到的远端应答；Drop 时自动调用对端 `free` 释放内存。
pub struct Answer {
    reply: Reply,
    api: Remote,
    body: usize,
}

impl Drop for Answer {
    fn drop(&mut self) {
        // SAFETY: the reply came from this table's `call` and is released once.
        unsafe { (self.api.0.free)(self.reply.owner) };
    }
}

impl Answer {
    fn data(&self) -> &[u8] {
        // SAFETY: the reply's memory lives until `free`, which runs on drop.
        unsafe { self.reply.data.get() }
    }

    pub fn get<T: DeserializeOwned>(&self) -> Result<T> {
        rmp_serde::from_slice(self.data().get(self.body..).unwrap_or_default()).context("bad plugin answer")
    }

    pub fn blob(&self, i: u32) -> Result<&[u8]> {
        let i = i as usize;
        anyhow::ensure!(i < self.reply.blob_count && !self.reply.blobs.is_null(), "missing plugin blob");
        // SAFETY: index and non-null pointer checked; memory lives until `free`.
        Ok(unsafe { (*self.reply.blobs.add(i)).get() })
    }
}

/// 出站调用中除消息体外的元信息参数。
#[derive(Clone, Copy, Default)]
pub struct To {
    pub method: u32,
    pub target: u64,
    pub task: u64,
    pub peer: u64,
}

impl Remote {
    /// 在读取其他字段前校验非空函数表指针及 `api.size == size_of::<Api>() as u32`。
    ///
    /// # Safety
    /// `api` 必须为空指针，或至少指向整个进程生命周期内有效 [`Api`] 表的 `size` 字段。
    pub unsafe fn attach(api: *const Api) -> Result<Self> {
        if api.is_null() {
            anyhow::bail!("{}", tr!("插件没有返回函数表", "the plugin returned no table"));
        }
        // SAFETY: `size` is at offset 0 of `Api`; read it before turning `api` into `&Api`.
        let size = unsafe { std::ptr::addr_of!((*api).size).read() };
        let want = size_of::<Api>() as u32;
        anyhow::ensure!(
            size == want,
            "{}",
            trf!("插件函数表大小是 {size}，期望 {want}：请换成配套的版本", "plugin table size is {size}, expected {want}: use matching versions")
        );
        // SAFETY: size matches `Api` and caller promised the table stays valid for the rest of the process.
        Ok(Self(unsafe { &*api }))
    }

    /// 标识此远端函数表的唯一键（用于按插件隔离失败记录）。
    #[must_use]
    pub(crate) fn key(self) -> usize {
        std::ptr::from_ref(self.0) as usize
    }

    /// 判断两个句柄是否指向同一对端函数表。
    #[must_use]
    pub fn same(self, other: Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }

    #[must_use]
    pub fn abi(self) -> u32 {
        self.0.abi
    }

    /// 发起跨边界方法调用；即使调用失败，也会一并返回对端收集的单项失败列表。
    pub fn call<A: Serialize>(self, to: To, args: &A, blobs: &[&[u8]]) -> (Result<Answer>, Vec<ItemError>) {
        let data = match rmp_serde::to_vec_named(args) {
            Ok(d) => d,
            Err(e) => return (Err(e.into()), Vec::new()),
        };
        let slices: Vec<Slice> = blobs.iter().map(|b| Slice::new(b)).collect();
        let call = Call {
            method: to.method,
            zh: u32::from(crate::i18n::zh()),
            task: to.task,
            target: to.target,
            peer: to.peer,
            data: Slice::new(&data),
            blobs: slices.as_ptr(),
            blob_count: slices.len(),
        };
        let mut reply = Reply::empty();
        // SAFETY: both structs are valid; the message outlives the call.
        unsafe { (self.0.call)(&raw const call, &raw mut reply) };
        let mut answer = Answer { reply, api: self, body: 0 };
        let head = (|| -> Result<(Head, usize)> {
            let d = answer.data();
            let n = d.first_chunk::<4>().map(|b| u32::from_le_bytes(*b) as usize).context("empty plugin answer")?;
            let end = 4usize.checked_add(n).context("plugin answer header overflow")?;
            let h = rmp_serde::from_slice(d.get(4..end).context("short plugin answer")?).context("bad plugin answer")?;
            Ok((h, end))
        })();
        match head {
            Err(e) => (Err(e), Vec::new()),
            Ok((Head { fault: Some(f), failed }, _)) => (Err(f.into_error()), failed),
            Ok((Head { fault: None, failed }, end)) => {
                answer.body = end;
                (Ok(answer), failed)
            }
        }
    }

    /// 发起跨边界方法调用并反序列化应答。
    pub fn ask<A: Serialize, R: DeserializeOwned>(self, to: To, args: &A) -> Result<R> {
        self.call(to, args, &[]).0?.get()
    }
}

/// 将收到的字节 blob 解码为 `f32` 采样数组；字节长度非 4 的倍数时报错。
pub fn samples(b: &[u8]) -> Result<Vec<f32>> {
    let (whole, rest) = b.as_chunks::<4>();
    anyhow::ensure!(rest.is_empty(), "sound blob of {} bytes is not whole f32 samples", b.len());
    Ok(whole.iter().map(|c| f32::from_ne_bytes(*c)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn echo(call: *const Call, out: *mut Reply) {
        // SAFETY: called through `Remote::call`.
        unsafe {
            serve(call, out, |i, failed| match i.method {
                1 => Out::with(
                    &i.args::<String>()?,
                    vec![Blob::Bytes(i.blob(0)?.to_vec()), Blob::Samples(Arc::new(Audio { channels: vec![vec![0.5, -1.0]], ..Audio::default() }), 0)],
                ),
                2 => Err(anyhow!("root").context("outer")),
                3 => Err(anyhow::Error::from(Cancelled)),
                4 => {
                    failed.push(ItemError { item: "a".into(), error: "b".into() });
                    Ok(Out::default())
                }
                _ => panic!("boom"),
            });
        }
    }

    static API: Api = Api { size: size_of::<Api>() as u32, abi: ABI, call: echo, free };

    #[test]
    fn messages_errors_and_panics_cross() {
        let r = Remote(&API);
        let to = |method| To { method, ..To::default() };
        let a = r.call(to(1), &"你好", &[b"blob"]).0.unwrap();
        assert_eq!((a.get::<String>().unwrap().as_str(), a.blob(0).unwrap(), samples(a.blob(1).unwrap()).unwrap()), ("你好", &b"blob"[..], vec![0.5, -1.0]));
        assert!(a.blob(2).is_err() && samples(&[0; 5]).is_err());
        let e = r.call(to(2), &(), &[]).0.err().unwrap();
        assert_eq!(e.chain().map(ToString::to_string).collect::<Vec<_>>(), ["outer", "root"]);
        assert!(is_cancelled(&r.call(to(3), &(), &[]).0.err().unwrap()));
        let (ok, failed) = r.call(to(4), &(), &[]);
        assert!(ok.is_ok() && failed[0].item == "a");
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        assert!(r.call(to(9), &(), &[]).0.err().unwrap().to_string().contains("boom"));
        std::panic::set_hook(hook);
    }
}
