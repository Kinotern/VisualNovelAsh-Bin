//! 二维动态模型的通用部分（和引擎无关）：
//!
//! * [`raster`]：网格的软件光栅化（透明度、混合、遮罩、乘色 / 屏幕色）；
//! * [`texture`]：贴图（KTX 容器、BC1–BC7、RGBA8）和缩小用的各级，改过的图编回原来的 KTX；
//! * [`bcn`]：块压缩的编码（BC1、BC2、BC3、BC7）；
//! * [`zip`]：ZIP（Live2D 的打包）：读，换掉几个文件、别的逐字节照旧地重写；
//! * [`live2d`]：Live2D Cubism 的模型（moc3 和各种 JSON）：无损解析、导出成 TOML、编回、打包、信息流、求值和绘制。

pub mod bcn;
pub mod live2d;
pub mod raster;
pub mod texture;
pub mod zip;
