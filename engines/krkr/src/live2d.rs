//! Live2D 的打包（`.l2d`，就是 ZIP）：`model3.json`、moc3、贴图（KTX）、动作。求值和绘制在 [`vnab_model`]。

use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_model::live2d::Model;
use vnab_model::live2d::motion::Motion;
use vnab_model::texture::{self, Texture};
use vnab_model::zip::{self, Zip};

use crate::images::{self, Image};

/// 马赛克格子的大小（屏幕像素），插件默认值 16.0
/// （静态逆向核实 `krkrlive2d.dll` 基址 `0x10000000`：`LAppModel` 构造 `RVA 0x163E0`/`0x16520`
/// 在 `RVA 0x164E8`/`0x164F4`、`0x16630`/`0x1663A` 及 `CubismRenderer_OpenGLES2` 构造 `RVA 0x40A00`
/// 在 `RVA 0x40B31`/`0x40B3B` 写入 `0x41800000 = 16.0f`，绘制 `RVA 0x44990` 以 `viewport / cell` 传入
/// `u_mosaicParam`（`RVA 0xE8134`）；脚本 `affinesourcelive2d.tjs` 亦设 `live2DMosaicSize = 16`）。
pub const MOSAIC: f32 = 16.0;

/// 这个引擎的 Live2D 约定：userdata3 里网格的值 `mosaic` 表示打马赛克，贴图没有预乘。
/// （静态逆向核实 `krkrlive2d.dll` 基址 `0x10000000`：`RVA 0x14270` 于 `RVA 0x143CA` 比对
/// `CubismModelUserData` 节点值 `"mosaic"`（`RVA 0xE422C`）；`LAppModel::SetupRenderer`（`RVA 0x1FE10`）
/// 调用 `IsPremultipliedAlpha(false)`（`RVA 0x45020`），且贴图加载 `RVA 0x1F740` 的两处调用
/// `RVA 0xD8A3`/`0x2028C` 均传 `premultiplied = 0`，`RVA 0x1F3A0` 跳过 PNG 预乘并以 libktx 直载 KTX。）
fn conventions() -> vnab_model::live2d::Conventions {
    vnab_model::live2d::Conventions { mosaic: Some("mosaic".into()), premultiplied: false }
}
/// 动画最多占多少内存（帧多、画布大的缩小一些画，不少画帧）。
const BUDGET: f32 = 192.0 * 1024.0 * 1024.0;

/// 一个打开的包。
#[derive(Debug)]
pub struct Package {
    bytes: Arc<Vec<u8>>,
    pub zip: Zip,
}

/// 看起来是不是（给开头几个字节）。
pub fn is_package(head: &[u8]) -> bool {
    zip::is_zip(head)
}

impl Package {
    pub fn open(bytes: Vec<u8>) -> Result<Self> {
        Self::open_shared(Arc::new(bytes))
    }

    /// 零拷贝复用已共享的包字节打开包。
    pub fn open_shared(bytes: Arc<Vec<u8>>) -> Result<Self> {
        let zip = Zip::parse(&bytes)?;
        Ok(Self { bytes, zip })
    }

    /// 共享原始包字节句柄（零克隆）。
    pub fn bytes_arc(&self) -> Arc<Vec<u8>> {
        self.bytes.clone()
    }

    /// 取出原始包字节（独占时不克隆）。
    pub fn into_bytes(self) -> Vec<u8> {
        Arc::unwrap_or_clone(self.bytes)
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let e = self.zip.find(name).with_context(|| trf!("包里没有 {name}", "{name} is not in the package"))?;
        self.zip.read(&self.bytes, e)
    }

    /// `model3.json` 的名字：没有的给 None，有几个的报错（定不了是哪个模型）。
    pub fn model3(&self) -> Result<Option<&str>> {
        let list: Vec<&str> = self.zip.entries.iter().map(|e| e.name.as_str()).filter(|n| n.to_lowercase().ends_with(".model3.json")).collect();
        match list.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(one)),
            many => bail!("{}", trf!("包里有几个 model3.json：{}", "the package has several model3.json: {}", many.join("、"))),
        }
    }

    fn model3_name(&self) -> Result<&str> {
        self.model3()?.context(tr!("包里没有 model3.json", "no model3.json in the package"))
    }

    /// 相对 `model3.json` 的文件；包里没有的给 None，读不出来的报错。
    fn file(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let dir = self.model3_name()?.rsplit_once('/').map(|x| x.0);
        let full = dir.map_or_else(|| name.to_owned(), |d| format!("{d}/{name}"));
        self.zip.find(&full).map(|e| self.zip.read(&self.bytes, e).with_context(|| full.clone())).transpose()
    }

    /// 模型。`model3.json` 引用的文件（moc3、姿势、用户数据）不在包里、读不出来的报错。
    pub fn model(&self) -> Result<Model> {
        let name = self.model3_name()?.to_owned();
        let files = |n: &str| -> Result<Vec<u8>> {
            self.file(n)?.with_context(|| trf!("model3.json 引用的 {n} 不在包里", "{n}, referenced by model3.json, is not in the package"))
        };
        Model::open(&self.read(&name)?, &files, &conventions())
    }

    pub fn motion(&self, file: &str) -> Result<Motion> {
        Motion::parse(&self.file(file)?.with_context(|| trf!("动作 {file} 不在包里", "motion {file} is not in the package"))?)
    }

    /// 贴图；`skip` 是丢掉的最大的几级。清单写的 `.png` 和同名的 `.ktx` 只能有一个（引擎插件按清单名读，包里换成了 KTX）：
    /// 清单写的名字包里有就用它，没有就用同名的 `.ktx`，两个都在的报错。
    pub fn textures(&self, model: &Model, skip: usize) -> Result<Vec<Texture>> {
        let ktx_of = |t: &str| format!("{}.ktx", t.rsplit_once('.').map_or(t, |x| x.0));
        for t in &model.textures {
            let ktx = ktx_of(t);
            let both = ktx != *t && self.file(t)?.is_some() && self.file(&ktx)?.is_some();
            ensure!(!both, "{}", trf!("贴图 {t} 和 {ktx} 都在，定不了用哪个", "both {t} and {ktx} exist; cannot tell which texture is used"));
        }
        let png = |b: &[u8]| images::decode(b).map(|i| texture::Image { width: i.width, height: i.height, rgba: i.rgba });
        let file = |n: &str| -> Result<Vec<u8>> {
            if let Some(b) = self.file(n)? {
                return Ok(b);
            }
            let ktx = ktx_of(n);
            self.file(&ktx)?.with_context(|| trf!("贴图 {n}（和 {ktx}）不在包里", "the texture {n} (nor {ktx}) is not in the package"))
        };
        model.load_textures(&file, &png, skip)
    }

    /// 里面的图：（名字，去掉扩展名）、内容。
    pub fn pictures(&self) -> impl Iterator<Item = (&str, Result<Vec<u8>>)> {
        let list = self.zip.entries.iter().filter(|e| {
            let n = e.name.to_lowercase();
            n.ends_with(".ktx") || n.ends_with(".png")
        });
        list.map(|e| (e.name.rsplit_once('.').map_or(e.name.as_str(), |x| x.0), self.zip.read(&self.bytes, e)))
    }
}

/// 打开的包的缓存：只留最近的一个（一个就有几十 MB）。
type Kept = Option<(String, Arc<Package>)>;

fn kept_lock() -> std::sync::MutexGuard<'static, Kept> {
    static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
    KEPT.get_or_init(Mutex::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 仅查询已缓存的包（不触发读取）。
pub fn peek_cached(key: &str) -> Option<Arc<Package>> {
    kept_lock().as_ref().filter(|(k, _)| k == key).map(|(_, p)| p.clone())
}

/// 写入最近打开的包缓存。
pub fn put_cached(key: &str, p: Arc<Package>) {
    *kept_lock() = Some((key.to_owned(), p));
}

/// 按键取包；没有就用 `read` 读出来打开。
pub fn cached(key: &str, read: impl FnOnce() -> Result<Vec<u8>>) -> Result<Arc<Package>> {
    if let Some(p) = peek_cached(key) {
        return Ok(p);
    }
    *kept_lock() = None;
    let p = Arc::new(Package::open(read()?)?);
    put_cached(key, p.clone());
    Ok(p)
}

/// 缩小着画时能丢掉几级贴图。
fn skip(scale: f32) -> usize {
    if scale > 0.0 && scale <= 0.5 { (1.0 / scale).log2().floor() as usize } else { 0 }
}

fn image(i: texture::Image) -> Image {
    Image { width: i.width, height: i.height, rgba: i.rgba }
}

/// 一张静止的图：默认姿势，或者某个动作的某一刻。`max` 是一边最大多少像素。
pub fn still(p: &Package, motion: Option<(&str, f32)>, max: u32) -> Result<Image> {
    let model = p.model()?;
    let view = model.view(max)?;
    let textures = p.textures(&model, skip(view.scale))?;
    let loaded = motion.map(|(f, t)| Ok::<_, anyhow::Error>((p.motion(f)?, t))).transpose()?;
    let pose = model.pose(loaded.as_ref().map(|(m, t)| (m, *t)));
    Ok(image(model.render(&pose, &textures, view, MOSAIC)?))
}

/// 取样的帧率：动作文件自己写的 `Meta.Fps`（motion3.json 必有的字段，读的时候已经查过是正数，见
/// [`vnab_model::live2d::motion::Motion::parse`]）。不另设上限：动作按多少帧做的就画多少帧。
fn rate(m: &Motion) -> f32 {
    m.fps
}

/// 一个动作画多少帧。
pub fn frame_count(m: &Motion) -> usize {
    ((m.duration * rate(m)).round() as usize).clamp(1, 1800)
}

/// 一个动作的各帧和每帧多少毫秒。帧多、画布大的缩小一些，免得占太多内存。
pub fn frames(p: &Package, motion: &str, max: u32, task: &Task) -> Result<(Vec<Image>, u32)> {
    let model = p.model()?;
    let m = p.motion(motion)?;
    let fps = rate(&m);
    let n = frame_count(&m);
    let full = model.view(max)?;
    let bytes = full.width as f32 * full.height as f32 * 4.0 * n as f32;
    let side = full.width.max(full.height);
    let view = if bytes > BUDGET { model.view((side as f32 * (BUDGET / bytes).sqrt()) as u32)? } else { full };
    let textures = p.textures(&model, skip(view.scale))?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        task.check()?;
        let pose = model.pose(Some((&m, i as f32 / fps)));
        out.push(image(model.render(&pose, &textures, view, MOSAIC)?));
    }
    Ok((out, (1000.0 / fps).round() as u32))
}

/// 模型的概要、参数表（给人看）。
pub fn describe(moc: &vnab_model::live2d::moc3::Moc3) -> Vec<String> {
    let mut out: Vec<String> = moc.summary().into_iter().map(|(k, v)| format!("{k:<12} {v}")).collect();
    let p = &moc.parameters;
    let get = |v: &[f32], i: usize| v.get(i).copied().unwrap_or(0.0);
    out.extend([String::new(), tr!("参数（最小、默认、最大）", "Parameters (min, default, max)").to_owned()]);
    out.extend(p.ids.iter().enumerate().map(|(i, id)| format!("  {id:<32} {:>8} {:>8} {:>8}", get(&p.min, i), get(&p.default, i), get(&p.max, i))));
    out.extend([String::new(), tr!("部件", "Parts").to_owned()]);
    out.extend(moc.parts.ids.iter().map(|id| format!("  {id}")));
    out.extend([String::new(), tr!("网格（贴图、点数）", "Art meshes (texture, points)").to_owned()]);
    let int = |v: &[i32], i: usize| v.get(i).copied().unwrap_or(0);
    out.extend(moc.meshes.ids.iter().enumerate().map(|(i, id)| format!("  {id:<32} {:>3} {:>6}", int(&moc.meshes.texture, i), int(&moc.meshes.points, i))));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 样本：包都打得开、动作都读得了；默认姿势和游戏里同名的静态图比。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_match_still_pictures() {
        for root in crate::samples::games() {
            let Ok(g) = crate::game::Game::open(Some(root.clone()), None) else { continue };
            for (a, i) in g.members().into_values() {
                let Ok(arc) = g.archive(a) else { continue };
                let name = arc.entries[i].name.clone();
                if crate::game::ext_of(&name) != "l2d" {
                    continue;
                }
                let p = Package::open(arc.read(i).unwrap()).unwrap();
                let model = p.model().unwrap_or_else(|e| panic!("{name}: {e:#}"));
                for (_, f) in &model.motions {
                    p.motion(f).unwrap_or_else(|e| panic!("{name} {f}: {e:#}"));
                }
                let at = std::time::Instant::now();
                let got = still(&p, None, 1920).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                let cover = got.rgba.chunks(4).filter(|p| p[3] > 250).count() as f64 / f64::from(got.width * got.height);
                // ev_cg001_02.l2d 对 cg001_02、cg001_02r1……
                let cache = crate::compose::Cache::default();
                let leaf = name.rsplit('/').next().unwrap_or_default().trim_end_matches(".l2d").trim_start_matches("ev_").to_owned();
                let names = std::iter::once(leaf.clone()).chain((1..5).map(|n| format!("{leaf}r{n}")));
                let stills = names.filter_map(|n| {
                    let m = g.find(&format!("{n}.dref")).or_else(|| g.find(&format!("{n}.tlg")))?;
                    let plan = crate::compose::plan(&g, &cache, m.0, m.1).ok()??;
                    let want = crate::compose::render(&g, &cache, &plan).ok()?;
                    (cover > 0.99).then(|| (n, difference(&got, &want)))
                });
                let best = stills.min_by(|x, y| x.1.total_cmp(&y.1));
                println!("{name}: {}×{} 动作 {} 覆盖 {cover:.2} 差 {best:?} {:.1?}", got.width, got.height, model.motions.len(), at.elapsed());
            }
        }
    }

    /// 平均每个通道差多少（0–255）。
    fn difference(a: &Image, b: &Image) -> f64 {
        let (w, h) = (a.width.min(b.width), a.height.min(b.height));
        let px = |i: &Image, x: u32, y: u32| {
            let at = ((u64::from(y) * u64::from(i.height) / u64::from(h)) * u64::from(i.width) + u64::from(x) * u64::from(i.width) / u64::from(w)) as usize * 4;
            let p = &i.rgba[at..at + 4];
            [0, 1, 2].map(|c| f64::from(p[c]) * f64::from(p[3]) / 255.0)
        };
        let mut sum = 0.0;
        for y in 0..h {
            for x in 0..w {
                let (p, q) = (px(a, x, y), px(b, x, y));
                sum += (0..3).map(|c| (p[c] - q[c]).abs()).sum::<f64>();
            }
        }
        sum / f64::from(w) / f64::from(h) / 3.0
    }
}
