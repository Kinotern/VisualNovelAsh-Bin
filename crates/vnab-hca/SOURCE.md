# HCA Rust 源码来源与改动

本 crate 的 HCA 模块取自 cridecoder 0.3.7：
https://crates.io/crates/cridecoder/0.3.7
原包 cridecoder-0.3.7.crate SHA-256：7562e2f9604c5daf900dd2ee3fabb93341544324f0d5c568a46588b9f241b93e。cridecoder 使用 MIT 许可证，全文见 LICENSE。该实现参考 clHCA；原 clHCA 的 ISC 式许可见 LICENSE-CLHCA。

本项目只把 HCA 模块纳入独立的 vnab-hca crate，其他 ACB/USM 模块未复制。该 crate 保留上游 Rust 2021 edition；工作区其他 crate 继续使用自己的 edition。与原版相比：

- decoder.rs：噪声重建使用随机状态的第 16–30 位，和 clHCA 的 random_out 相同。
- decoder.rs：HFR 低频带索引在组前半向下、组后半向上移动。
- decoder.rs：MS stereo 作用于 0..base_band_count。
- hca_file.rs：增加 validate_key，按旧 C 实现检查前 8 个块，拒绝负评分。
- vnab-media 的 hca.rs：做输入长度、输出大小和有效帧数检查，逐帧填入平面 f32 PCM。

独立测试包的未修正版本对 NekoConne 的 slowTempo AWB 能输出正确的 48 kHz、双声道和 6,912,003 帧，但相对于 vgmstream r2168，整曲误差 RMS 为 0.0006678，首六帧超出现有 1e-5 回归阈值。上述三个算法差异来自与 clHCA 的逐段对照。修正后的 PCM 仍须由用户编译运行实盘回归确认。
