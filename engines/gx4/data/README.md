# FSB5 Vorbis setup 数据的源码与审计

这里保留 [vgmstream 许可](LICENSE.vgmstream)。15 个 setup packet 已放在
[`../src/setup_packets.rs`](../src/setup_packets.rs) 的 Rust 文本源码中；仓库不再提交 `.bin`。
这些字节是 Vorbis type-5 头包中的位打包码书和解码配置，不是可读的算法源码。
每个数组标注 FSB setup ID、字节数、SHA-256 与十六进制偏移，便于查看差异。

固定来源：[vgmstream `3a833c7bde6b2dab5f6051aa0863cb475e54acf7`](https://github.com/vgmstream/vgmstream/blob/3a833c7bde6b2dab5f6051aa0863cb475e54acf7/src/coding/libs/vorbis_codebooks_fsb.h)，其中的 `vcb_<ID>` C 数组与原 15 个 `.bin` 全部逐字节相同。

重建方法：下载上述固定版本的 `vorbis_codebooks_fsb.h`，运行：

```powershell
pwsh scripts/generate-gx4-setup.ps1 -HeaderPath C:\path\to\vorbis_codebooks_fsb.h
pwsh scripts/generate-gx4-setup.ps1 -HeaderPath C:\path\to\vorbis_codebooks_fsb.h -Check
```

生成器只取已列明的 15 个 ID，校验每份 SHA-256 和 `\x05vorbis` 包头。`-Check` 只比较当前源码，不修改文件。
