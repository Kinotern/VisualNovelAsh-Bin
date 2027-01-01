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

`engines/artemis` 的 pf6/pf8 目录结构及 SHA-1 XOR 算法参考同仓库
`ArcFormats/Artemis/ArcPFS.cs`（Copyright (C) 2016-2017 by morkt，MIT）。
Rust 流式读取、随机定位与实际超过 4 GiB 封包的数据段验证由本项目实现。

```
Copyright (C) 2016 by morkt
Copyright (C) 2016-2017 by morkt (Artemis PFS)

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

## wushiZIP

作者项目：[Wugitshi/wushiZIP](https://github.com/Wugitshi/wushiZIP)；参考检出：
[Kinotern/wushiZIP](https://github.com/Kinotern/wushiZIP) `4db33bc049821f22fe56a85d9f184f2566d863f2` 的 PC 媒体载荷读取与预览流程。
本项目的 Rust 实现位于 `crates/vnab-archive`，实际归档读取调用用户已安装的 7-Zip；不随本项目分发
wushiZIP、其归档后端、密码本或密码字典。

检查时，参考检出的仓库根目录和 PC 目录未见适用于 wushiZIP 主体的许可证文件；作者仓库公开页面也未列出主体许可证。
上游 `third-party/` 及各组件目录中的许可适用于相应组件，不能作为 wushiZIP 主体的许可。本节记录来源，不为其指定或代填许可证。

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

离屏回归：在测试平台回收绘制帧时清空调试控件边界，避免已消失的控件留下过期定位。
基本 `test-support` 采用标准库回溯；完整的上游测试辅助依赖可用 `full-test-support` 启用。这些改动不参与正式应用的测试平台代码。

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

## FreeMote（PSB/E-mote格式与纹理参考）

PSB/PSZ、E-mote格式、RL分组及调色板读取研究参考[FreeMote](https://github.com/UlyssesWu/FreeMote)，作者Ulysses Wu及上游贡献者；本地核对提交`d87be1f3b8458c81822825fd6d56123d4df860b4`。类型7名称参考`FreeMote.PsBuild/MmoTypes.cs`的`ClipLayerItem`。原生裁剪语义经游戏DLL静态分析，Rust实现由本项目编写，未移植其C#渲染器或链接FreeMote二进制。

FreeMote采用**CC BY-NC-SA 4.0**；项目根许可证与综合许可通知原样保存于`third_party/freemote/`。以下按其README要求保留完整`FreeMote.LICENSE.txt`，与本文件一同进入发布产物。

```text
FreeMote is licensed under CC BY-NC-SA 4.0 license. AUTHOR: Ulysses Wu (wdwxy12345@gmail.com)

This work (FreeMote) is licensed under the Creative Commons Attribution-NonCommercial-ShareAlike 4.0 International License.
To view a copy of this license, visit http://creativecommons.org/licenses/by-nc-sa/4.0/ or send a letter to Creative Commons, PO Box 1866, Mountain View, CA 94042, USA.

Some outputs of FreeMote are also licensed under CC BY-NC-SA 4.0 since they are "built upon" FreeMote.
Check this page if you are not sure about FreeMote licensing: https://github.com/UlyssesWu/FreeMote/wiki/License

------------------------------
Some codes are borrowed from other projects with no license specified. Thanks for the following AUTHORS:

gdkchan (https://github.com/gdkchan)
mfascia (https://github.com/mfascia)
Singyuen Yip (yeshengyuan@foxmail.com)
Maarten Meuris (https://github.com/Nyerguds)
Rick Strahl (https://github.com/RickStrahl)

------------------------------
psbfile (licensed under MIT) is a reference for PSB format related codes. AUTHOR: number201724 (https://github.com/number201724)

The MIT License (MIT)

Copyright (c) 2015 number201724

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS
FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER
IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

------------------------------
DxtUtil code is licensed under Ms-PL. AUTHOR: MonoGame (http://www.monogame.net)

﻿Microsoft Public License (Ms-PL)
MonoGame - Copyright © 2009-2017 The MonoGame Team

All rights reserved.

This license governs use of the accompanying software. If you use the software,
you accept this license. If you do not accept the license, do not use the
software.

1. Definitions

The terms "reproduce," "reproduction," "derivative works," and "distribution"
have the same meaning here as under U.S. copyright law.

A "contribution" is the original software, or any additions or changes to the
software.

A "contributor" is any person that distributes its contribution under this
license.

"Licensed patents" are a contributor's patent claims that read directly on its
contribution.

2. Grant of Rights

(A) Copyright Grant- Subject to the terms of this license, including the
license conditions and limitations in section 3, each contributor grants you a
non-exclusive, worldwide, royalty-free copyright license to reproduce its
contribution, prepare derivative works of its contribution, and distribute its
contribution or any derivative works that you create.

(B) Patent Grant- Subject to the terms of this license, including the license
conditions and limitations in section 3, each contributor grants you a
non-exclusive, worldwide, royalty-free license under its licensed patents to
make, have made, use, sell, offer for sale, import, and/or otherwise dispose of
its contribution in the software or derivative works of the contribution in the
software.

3. Conditions and Limitations

(A) No Trademark License- This license does not grant you rights to use any
contributors' name, logo, or trademarks.

(B) If you bring a patent claim against any contributor over patents that you
claim are infringed by the software, your patent license from such contributor
to the software ends automatically.

(C) If you distribute any portion of the software, you must retain all
copyright, patent, trademark, and attribution notices that are present in the
software.

(D) If you distribute any portion of the software in source code form, you may
do so only under this license by including a complete copy of this license with
your distribution. If you distribute any portion of the software in compiled or
object code form, you may only do so under a license that complies with this
license.

(E) The software is licensed "as-is." You bear the risk of using it. The
contributors give no express warranties, guarantees or conditions. You may have
additional consumer rights under your local laws which this license cannot
change. To the extent permitted under your local laws, the contributors exclude
the implied warranties of merchantability, fitness for a particular purpose and
non-infringement.

------------------------------
ImageTLG, ArcPSB, PspDecompression, Bc7Decoder code is licensed under MIT. AUTHOR: morkt (https://github.com/morkt)

The MIT License (MIT)

Copyright (c) 2014-2018 morkt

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

------------------------------
CommandLineUtils is licensed under Apache License 2.0. AUTHOR: Nate McMaster (https://github.com/natemcmaster)

Apache License
Version 2.0, January 2004
http://www.apache.org/licenses/

TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

1. Definitions.

    "License" shall mean the terms and conditions for use, reproduction,
    and distribution as defined by Sections 1 through 9 of this document.

    "Licensor" shall mean the copyright owner or entity authorized by
    the copyright owner that is granting the License.

    "Legal Entity" shall mean the union of the acting entity and all
    other entities that control, are controlled by, or are under common
    control with that entity. For the purposes of this definition,
    "control" means (i) the power, direct or indirect, to cause the
    direction or management of such entity, whether by contract or
    otherwise, or (ii) ownership of fifty percent (50%) or more of the
    outstanding shares, or (iii) beneficial ownership of such entity.

    "You" (or "Your") shall mean an individual or Legal Entity
    exercising permissions granted by this License.

    "Source" form shall mean the preferred form for making modifications,
    including but not limited to software source code, documentation
    source, and configuration files.

    "Object" form shall mean any form resulting from mechanical
    transformation or translation of a Source form, including but
    not limited to compiled object code, generated documentation,
    and conversions to other media types.

    "Work" shall mean the work of authorship, whether in Source or
    Object form, made available under the License, as indicated by a
    copyright notice that is included in or attached to the work
    (an example is provided in the Appendix below).

    "Derivative Works" shall mean any work, whether in Source or Object
    form, that is based on (or derived from) the Work and for which the
    editorial revisions, annotations, elaborations, or other modifications
    represent, as a whole, an original work of authorship. For the purposes
    of this License, Derivative Works shall not include works that remain
    separable from, or merely link (or bind by name) to the interfaces of,
    the Work and Derivative Works thereof.

    "Contribution" shall mean any work of authorship, including
    the original version of the Work and any modifications or additions
    to that Work or Derivative Works thereof, that is intentionally
    submitted to Licensor for inclusion in the Work by the copyright owner
    or by an individual or Legal Entity authorized to submit on behalf of
    the copyright owner. For the purposes of this definition, "submitted"
    means any form of electronic, verbal, or written communication sent
    to the Licensor or its representatives, including but not limited to
    communication on electronic mailing lists, source code control systems,
    and issue tracking systems that are managed by, or on behalf of, the
    Licensor for the purpose of discussing and improving the Work, but
    excluding communication that is conspicuously marked or otherwise
    designated in writing by the copyright owner as "Not a Contribution."

    "Contributor" shall mean Licensor and any individual or Legal Entity
    on behalf of whom a Contribution has been received by Licensor and
    subsequently incorporated within the Work.

2. Grant of Copyright License. Subject to the terms and conditions of
    this License, each Contributor hereby grants to You a perpetual,
    worldwide, non-exclusive, no-charge, royalty-free, irrevocable
    copyright license to reproduce, prepare Derivative Works of,
    publicly display, publicly perform, sublicense, and distribute the
    Work and such Derivative Works in Source or Object form.

3. Grant of Patent License. Subject to the terms and conditions of
    this License, each Contributor hereby grants to You a perpetual,
    worldwide, non-exclusive, no-charge, royalty-free, irrevocable
    (except as stated in this section) patent license to make, have made,
    use, offer to sell, sell, import, and otherwise transfer the Work,
    where such license applies only to those patent claims licensable
    by such Contributor that are necessarily infringed by their
    Contribution(s) alone or by combination of their Contribution(s)
    with the Work to which such Contribution(s) was submitted. If You
    institute patent litigation against any entity (including a
    cross-claim or counterclaim in a lawsuit) alleging that the Work
    or a Contribution incorporated within the Work constitutes direct
    or contributory patent infringement, then any patent licenses
    granted to You under this License for that Work shall terminate
    as of the date such litigation is filed.

4. Redistribution. You may reproduce and distribute copies of the
    Work or Derivative Works thereof in any medium, with or without
    modifications, and in Source or Object form, provided that You
    meet the following conditions:

    (a) You must give any other recipients of the Work or
        Derivative Works a copy of this License; and

    (b) You must cause any modified files to carry prominent notices
        stating that You changed the files; and

    (c) You must retain, in the Source form of any Derivative Works
        that You distribute, all copyright, patent, trademark, and
        attribution notices from the Source form of the Work,
        excluding those notices that do not pertain to any part of
        the Derivative Works; and

    (d) If the Work includes a "NOTICE" text file as part of its
        distribution, then any Derivative Works that You distribute must
        include a readable copy of the attribution notices contained
        within such NOTICE file, excluding those notices that do not
        pertain to any part of the Derivative Works, in at least one
        of the following places: within a NOTICE text file distributed
        as part of the Derivative Works; within the Source form or
        documentation, if provided along with the Derivative Works; or,
        within a display generated by the Derivative Works, if and
        wherever such third-party notices normally appear. The contents
        of the NOTICE file are for informational purposes only and
        do not modify the License. You may add Your own attribution
        notices within Derivative Works that You distribute, alongside
        or as an addendum to the NOTICE text from the Work, provided
        that such additional attribution notices cannot be construed
        as modifying the License.

    You may add Your own copyright statement to Your modifications and
    may provide additional or different license terms and conditions
    for use, reproduction, or distribution of Your modifications, or
    for any such Derivative Works as a whole, provided Your use,
    reproduction, and distribution of the Work otherwise complies with
    the conditions stated in this License.

5. Submission of Contributions. Unless You explicitly state otherwise,
    any Contribution intentionally submitted for inclusion in the Work
    by You to the Licensor shall be under the terms and conditions of
    this License, without any additional terms or conditions.
    Notwithstanding the above, nothing herein shall supersede or modify
    the terms of any separate license agreement you may have executed
    with Licensor regarding such Contributions.

6. Trademarks. This License does not grant permission to use the trade
    names, trademarks, service marks, or product names of the Licensor,
    except as required for reasonable and customary use in describing the
    origin of the Work and reproducing the content of the NOTICE file.

7. Disclaimer of Warranty. Unless required by applicable law or
    agreed to in writing, Licensor provides the Work (and each
    Contributor provides its Contributions) on an "AS IS" BASIS,
    WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
    implied, including, without limitation, any warranties or conditions
    of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
    PARTICULAR PURPOSE. You are solely responsible for determining the
    appropriateness of using or redistributing the Work and assume any
    risks associated with Your exercise of permissions under this License.

8. Limitation of Liability. In no event and under no legal theory,
    whether in tort (including negligence), contract, or otherwise,
    unless required by applicable law (such as deliberate and grossly
    negligent acts) or agreed to in writing, shall any Contributor be
    liable to You for damages, including any direct, indirect, special,
    incidental, or consequential damages of any character arising as a
    result of this License or out of the use or inability to use the
    Work (including but not limited to damages for loss of goodwill,
    work stoppage, computer failure or malfunction, or any and all
    other commercial damages or losses), even if such Contributor
    has been advised of the possibility of such damages.

9. Accepting Warranty or Additional Liability. While redistributing
    the Work or Derivative Works thereof, You may choose to offer,
    and charge a fee for, acceptance of support, warranty, indemnity,
    or other liability obligations and/or rights consistent with this
    License. However, in accepting such obligations, You may act only
    on Your own behalf and on Your sole responsibility, not on behalf
    of any other Contributor, and only if You agree to indemnify,
    defend, and hold each Contributor harmless for any liability
    incurred by, or claims asserted against, such Contributor by reason
    of your accepting any such warranty or additional liability.

END OF TERMS AND CONDITIONS

------------------------------
PostProcessing (Untile/Unswizzle), GetPixelCoordinatesPSP code is licensed under MIT. AUTHOR: xdaniel (https://github.com/xdanieldzd)
The MIT License (MIT)

Copyright (c) 2016 xdaniel (Daniel R.) / DigitalZero Domain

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

------------------------------
VGAudio is licensed under MIT. AUTHOR: Thealexbarney (https://github.com/Thealexbarney)

The MIT License (MIT)

Copyright (c) Thealexbarney 2016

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

------------------------------
AstcDecoder code is licensed under MIT. AUTHOR: mafaca (https://github.com/mafaca)

MIT License

Copyright (c) 2020 mafaca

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

------------------------------
bc7enc.exe is licensed under MIT. AUTHOR: Richard Geldreich, Jr. (https://github.com/richgel999)

MIT License
Copyright(c) 2020-2021 Richard Geldreich, Jr.
Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files(the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and / or sell copies
of the Software, and to permit persons to whom the Software is furnished to do
so, subject to the following conditions :
The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.
THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

------------------------------
LightCodec is licensed under LGPL-2.1. AUTHOR: unknowall (sgfree@hotmail.com)

------------------------------
```

## AssetStudio

Unity 对象字段布局核对参考 [AssetStudio](https://github.com/Perfare/AssetStudio)：
`Classes/ResourceManager.cs`、`Classes/AssetBundle.cs` 的资源映射与 PPtr，以及前期
`Classes/Sprite.cs`、`Classes/Mesh.cs` 的 Sprite 2018 字段与顶点布局。
本项目在 `crates/vnab-unity-browser` 中以 Rust 实现有边界检查的读取与预览；未随附游戏资源。
AssetStudio 使用 [MIT 许可证](https://github.com/Perfare/AssetStudio/blob/master/LICENSE)。

```
MIT License

Copyright (c) 2016 Radu
Copyright (c) 2016-2020 Perfare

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

### TypeTreeDumps（Unity 字段核对参考）

- 项目：https://github.com/AssetRipper/TypeTreeDumps
- 核对数据：提交 `790599aa015fe0ad618b8e38abda90a5cc484c41` 的 `InfoJson/2019.4.33f1.json`。
- 用途：核对 Sprite / SpriteAtlas 的 Player 序列化字段及对齐；本仓库的确切版本 JSON 复用既有已核对的结构元数据，并在 CE/Futuro 主资源上严格验证。没有引入或分发该项目的工具代码；Texture2D / AudioClip 树来自两作自带普通 UnityFS。

### oozextract（Unreal 资源块解压）

`engines/unreal` 使用 [oozextract 0.5.8](https://docs.rs/crate/oozextract/0.5.8) 读取 Oodle 压缩块。
[上游仓库](https://github.com/lvlvllvlvllvlvl/oozextract) 的该版本 Cargo 清单声明 MIT 许可。插件未附带游戏中的 Oodle DLL。

### Unreal SoundWave / BINKA

Rust 实现用 [RustFFT 6.4.1](https://github.com/ejmahler/RustFFT)（MIT OR Apache-2.0）计算逆变换。
格式核对参考 [vgmstream 的 UEBA 头部](https://github.com/vgmstream/vgmstream/blob/master/src/meta/ueba.c)
和 FFmpeg 9.1 的 `libavformat/binka.c`、`libavcodec/binkaudio.c`、`libavcodec/wma_freqs.c`（见上文 FFmpeg）。
波形验证使用独立的 FFmpeg 测试构建，不作为此解码器的运行时依赖。

### Unreal 图像预览

- [resvg 0.45.1](https://github.com/linebender/resvg)（Apache-2.0 OR MIT）：在内存中渲染独立 SVG 图标，禁用外部图片引用。
- [half 2.7.1](https://github.com/VoidStarKat/half-rs)（MIT OR Apache-2.0）：读取 PF_FloatRGBA 纹理的半精度浮点通道。
