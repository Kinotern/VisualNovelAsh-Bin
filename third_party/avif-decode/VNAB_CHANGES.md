# vnab 本地调整

来源：crates.io avif-decode 3.0.0，https://github.com/kornelski/avif-decode ，BSD-3-Clause。

- 保留库的四个源文件及原始许可证；去除 CLI / lodepng 与包内开发配置。
- rav1d 1.1.0 禁用默认 asm，开启 8 / 16 位纯 Rust 软件解码；不调用 NASM 或 C 编译器。
- 解码设置增加 64M 像素上限；vnab 输出仍受 RGBA 尺寸检查限制。
- 用于 Ren’Py 的 AVIF 静态图预览，避免依赖显卡的 AV1 解码能力。
