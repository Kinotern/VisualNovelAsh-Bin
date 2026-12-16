# 第三方声明

## vnlens

本项目的脚本 IR 模型（`crates/vnab-core/src/ir/`）参考并改编自
[vnlens](https://github.com/bfloat16/vnlens)；分层架构、引擎识别流程（PE 证据 → 目录布局 → 冲突报错）、
任务取消与进度、格式支持表的写法也参照了它。YU-RIS 插件（`engines/yuris`）参考了它对 YPF、YBN、YCG、YSMV 的说明和识别规则（实现另写，
按 exe 的静态分析核对）。KiriKiri 插件（`engines/krkr`）的 XP3、Cxdec / Hxv4、TLG、PSB、TJS2 参考了它的 krkr 部分（提交 158be36，其中 Hxv4 部分改编自 xp3-brute；实现另写，用样本的 Adler-32 核对）。vnlens 以 MIT 许可证发布（其 `Cargo.toml` 的
`license = "MIT"`）。

```
MIT License

Copyright (c) bfloat16

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## GARbro / GARbro-Mod

`engines/softpal` 的 PAC 目录结构、GE-PGD 行预测和 PGD3 XOR 差分算法参考用户提供的
GARbro-Mod 源码 `ArcFormats/Softpal/ArcPAC.cs`、`ImagePGD.cs`，并用 koikake 实盘重新实现与校验。
原格式实现版权声明为 Copyright (C) 2016 by morkt，以 MIT 许可发布。

```
Copyright (C) 2016 by morkt

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## GPUI

界面库 [GPUI](https://github.com/zed-industries/zed)（Zed Industries，Apache-2.0）。单行输入框
`crates/vnab-gui/src/input.rs` 改编自 GPUI 的 `examples/input.rs`（Apache License 2.0，
<https://www.apache.org/licenses/LICENSE-2.0>）；改动：做成可复用组件、加了变更 / 提交 / 取消事件、
深色样式、Ctrl 快捷键、去掉会 panic 的路径。

## bcdec_rs

压缩贴图（BC1–BC7）的解码用 [bcdec_rs](https://github.com/ScanMountGoat/image_dds)（MIT）。

Live2D、E-mote 的求值（`crates/vnab-model`、`engines/krkr/src/emote`）按样本游戏里插件的静态分析另写，没有用它们的代码。
Live2D、Cubism 是 Live2D Inc. 的商标，E-mote 是 M2 的商标；本项目和它们没有关系。

## FFmpeg

音视频预览与转码使用静态链接于 `lib/vnab_media.dll` 的 FFmpeg 9.1（LGPL 2.1 或更新版本）。
仓库内的 `third_party/ffmpeg/include` 与 `lib` 是按 `build.sh` 从 [FFmpeg 9.1 官方源码](https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz) 构建的 Windows x64 MSVC 静态库；源码 SHA-256 为 `1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433`。
构建只启用纯 LGPL 组件，含 CRI HCA、USM、IVF 的解封装及 HCA/VP9 解码；运行时不需外部 `ffmpeg.exe`。
许可证见 `third_party/ffmpeg/COPYING.LGPLv2.1` 与 `LICENSE.md`，可复现的配置及构建命令见 `build.sh`。

## enigma-rs

Enigma Protector（x86 / x64）的静态脱壳、配置投影推导、32 位节盐值搜索、IDEA-128 导入表恢复、VM 反虚拟化与加密 EVB 虚拟容器提取（`crates/vnab-core/src/unpack/enigma/`）移植自 [enigma-rs](https://github.com/bfloat16/enigma_rs)（Apache License 2.0，全文见 `third_party/enigma-rs/LICENSE-APACHE`）。改动：合并旧版 4 字节导入标志兼容逻辑（跳过零占位、地址字段重基址、同 API 去重与冲突检查）、新增基于 Windows 系统 `d3d11.dll` / `d3dcompiler_47.dll` 的 HLSL Compute Shader（`cs_5_0`）GPU 盐值搜索并保留多核 CPU 回退；补充 x86/x64 VM 库接口、任务取消、结构化中英日志和完整 EVB 文件输出；不启动输入程序或调用其授权逻辑。

## GPUI（third_party/gpui）

`third_party/gpui` 是 crates.io 上 gpui 0.2.2 的副本（Apache-2.0，许可证见其中的 `LICENSE-APACHE`），
通过根 `Cargo.toml` 的 `[patch.crates-io]` 使用。改动：`build.rs`——release 构建预编译着色器时，
原版只在 `GPUI_FXC_PATH`、`PATH` 和 `C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0` 里找 `fxc.exe`；
这里另外按 `WindowsSdkBinPath` / `WindowsSdkDir` 和注册表 `KitsRoot10` 在所有已装的 Windows SDK 版本里找
（新版本优先），找不到时报出怎么解决。另外 `src/taffy.rs` 两个浮点字面量写明了 `_f32`（rustc 将要拒绝原写法，语义不变）。删掉了没用到的 examples、tests。
触摸：`PlatformInput::Touch`（Windows 的 `WM_POINTER*`，手指）、`App::set_input_filter`、`Window::dispatch_event_unfiltered`、`Window::scroll_axes_at`
（`interactive.rs`、`app.rs`、`window.rs`、`elements/div.rs`、`elements/list.rs`、`platform/windows/events.rs`），手势在 `crates/vnab-gui/src/touch.rs`。
依赖维护：将 `stacksafe` 从 0.1.4 升至 1.0.3，保留界面递归布局的栈保护；新版宏已移除 `proc-macro-error2`，消除其私有 `proc_macro` 重导出导致的未来 Rust 不兼容警告。未通过屏蔽 lint 隐藏问题。

## CRI HCA Rust 解码器

crates/vnab-hca 的 HCA Rust 源码基于 [cridecoder 0.3.7](https://github.com/seiunx-dev/cridecoder)（MIT，许可证见 crates/vnab-hca/LICENSE），并修正了与 clHCA 对照发现的噪声、HFR 和 MS stereo 计算差异。源码来源、包校验值与改动清单见 crates/vnab-hca/SOURCE.md。该实现参考 [vgmstream clHCA](https://github.com/vgmstream/vgmstream/tree/r2168/src/coding/libs)；其 ISC 式许可保留于 crates/vnab-hca/LICENSE-CLHCA。HCA 不再编译 C 解码源码；FFmpeg DLL 仍用于其他媒体格式。

## vgmstream FSB Vorbis codebooks

共享 Unity 库的 `crates/vnab-unity/src/setup_packets.rs` 复用这些码表；`extra_setup_packets.rs` 另包含同一固定提交中的 `0x20591E7A`、`0x6D39BF3E`、`0x961F2E55`。DDLC Plus 所需的额外 setup 也在此共享表中，完整ID及SHA256见 `crates/vnab-unity/data/extra_setup_packets.json`。共享库的许可副本位于 `crates/vnab-unity/data/LICENSE.vgmstream`。

`engines/gx4/src/setup_packets.rs` 中的 15 份 FSB5 Vorbis setup packet
从 [vgmstream](https://github.com/vgmstream/vgmstream) 固定提交
`3a833c7bde6b2dab5f6051aa0863cb475e54acf7` 的
`src/coding/libs/vorbis_codebooks_fsb.h` 提取为 Rust 文本源码。
`scripts/generate-gx4-setup.ps1` 可重建和逐字节核对；原项目的版权与 ISC 式许可全文见
`engines/gx4/data/LICENSE.vgmstream`。GX4 插件的封装与解码代码另写。

```text
Copyright (c) 2008-2025 Adam Gashlin, Fastelbja, Ronny Elfert, bnnm,
                        Christopher Snowhill, NicknineTheEagle, bxaimc,
                        Thealexbarney, CyberBotX, EdnessP, et al

Portions Copyright (c) 2004-2008, Marko Kreen
Portions Copyright 2001-2007  jagarl / Kazunori Ueno <jagarl@creator.club.ne.jp>
Portions Copyright (c) 1998, Justin Frankel/Nullsoft Inc.
Portions Copyright (C) 2006 Nullsoft, Inc.
Portions Copyright (c) 2005-2007 Paul Hsieh
Portions Copyright (C) 2000-2004 Leshade Entis, Entis-soft.
Portions Public Domain originating with Sun Microsystems

Permission to use, copy, modify, and distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```



## bzip2 / libbz2-rs-sys

BKEngine 插件使用 [bzip2 0.6.1](https://github.com/trifectatechfoundation/bzip2-rs) 的默认 Rust 后端 [libbz2-rs-sys 0.2.5](https://github.com/trifectatechfoundation/libbzip2-rs)，用于 BKARC 索引及资源解压。未启用 bzip2-sys C 后端。

bzip2 选择 MIT 许可：

```text
Copyright (c) 2014-2025 Alex Crichton and Contributors

Permission is hereby granted, free of charge, to any
person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the
Software without restriction, including without
limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software
is furnished to do so, subject to the following
conditions:

The above copyright notice and this permission notice
shall be included in all copies or substantial portions
of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.

```

libbz2-rs-sys 使用 bzip2-1.0.6 许可：

```text

--------------------------------------------------------------------------

The original program, "bzip2", the associated library "libbzip2", and all
documentation, are

Copyright (C) 1996-2021 Julian R Seward.
Copyright (C) 2019-2020 Federico Mena Quintero
Copyright (C) 2021 Micah Snyder

This Rust translation, "libbzip2-rs" is a derived work based on "bzip2" and
"libbzip2", and is Copyright (C) 2024-2025 Trifecta Tech Foundation and contributors

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:

1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.

2. The origin of this software must not be misrepresented; you must
   not claim that you wrote the original software.  If you use this
   software in a product, an acknowledgment in the product
   documentation would be appreciated but is not required.

3. Altered source versions must be plainly marked as such, and must
   not be misrepresented as being the original software.

4. The name of the author may not be used to endorse or promote
   products derived from this software without specific prior written
   permission.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS
OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY
DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE
GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY,
WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

Julian Seward, jseward@acm.org
bzip2/libbzip2 version 1.1.0 of 6 September 2010

--------------------------------------------------------------------------

```

## Ren’Py 与 unrpyc（格式研究参考）

`engines/renpy` 的 RPA 索引、RPYC 槽表和 AST 字段依据游戏附带的 Ren’Py
`loader.py` / `script.py` / `ast.py`、官方文档及
[unrpyc](https://github.com/CensoredUsername/unrpyc) 交叉研究，以 Rust 独立实现。
未包含 Python 反编译器、运行时或游戏内容；不执行 pickle GLOBAL / REDUCE。
Ren’Py 与 unrpyc 均使用 MIT 许可；格式交叉参考还包括
[rpatool](https://github.com/shizmob/rpatool)，未复制其实现。

### AVIF 软件解码

Ren’Py 插件使用 `third_party/avif-decode`（上游 3.0.0，BSD-3-Clause）及
`rav1d`（1.1.0，BSD-2-Clause）执行软件解码。本地调整见
`third_party/avif-decode/VNAB_CHANGES.md`，原始许可全文如下。

#### avif-decode

```
Copyright 2021 Kornel Lesiński

Redistribution and use in source and binary forms, with or without modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice, this list of conditions and the following disclaimer in the documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its contributors may be used to endorse or promote products derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

```

#### rav1d

```
Copyright © 2018-2019, VideoLAN and dav1d authors
Copyright © 2023-2024, VideoLAN, dav1d authors, and Internet Security Research Group
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are met:

1. Redistributions of source code must retain the above copyright notice, this
   list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright notice,
   this list of conditions and the following disclaimer in the documentation
   and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

```
