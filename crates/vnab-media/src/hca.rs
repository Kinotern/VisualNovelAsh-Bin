//! Decode CRI HCA directly in Rust. The caller has already split an AWB track.

use std::io::Cursor;

use anyhow::{Context, Result, ensure};
use vnab_core::browse::Audio;
use vnab_hca::hca::HcaDecoder;

pub(crate) fn decode(bytes: &[u8], key: u64, subkey: u16) -> Result<(Audio, String)> {
    decode_stream(bytes, Some((key, subkey)), &vnab_core::Task::silent())
}

pub fn decode_plain(bytes: &[u8], task: &vnab_core::Task) -> Result<(Audio, String)> {
    decode_stream(bytes, None, task)
}

fn decode_stream(bytes: &[u8], key: Option<(u64, u16)>, task: &vnab_core::Task) -> Result<(Audio, String)> {
    task.check()?;
    let mut decoder = HcaDecoder::from_reader(Cursor::new(bytes)).context("读取 HCA 文件头失败")?;
    ensure!(key.is_some() || decoder.is_plain(), "此 HCA 不是明文音轨");
    let info = decoder.info().clone();
    let channels = usize::try_from(info.channel_count).context("HCA 声道数无效")?;
    ensure!((1..=16).contains(&channels), "HCA 声道数无效");
    ensure!(info.sampling_rate > 0 && info.block_size > 0 && info.block_count > 0, "HCA 文件头参数无效");
    ensure!(info.samples_per_block > 0 && info.samples_per_block <= 8192, "HCA 每块采样数无效");

    let data_end = u64::from(info.header_size).checked_add(u64::from(info.block_size) * u64::from(info.block_count)).context("HCA 块长度溢出")?;
    ensure!(data_end <= bytes.len() as u64, "HCA 文件未包含声明的全部音频块");
    let raw_frames = u64::from(info.block_count).checked_mul(info.samples_per_block as u64).context("HCA 帧数溢出")?;
    let trim = u64::from(info.encoder_delay) + u64::from(info.encoder_padding);
    ensure!(trim < raw_frames, "HCA 编码延迟或尾部填充无效");
    let frames = usize::try_from(raw_frames - trim).context("HCA 帧数超出平台范围")?;
    let pcm_bytes = frames.checked_mul(channels).and_then(|n| n.checked_mul(4)).context("HCA PCM 输出长度溢出")?;
    ensure!(pcm_bytes <= 1024 * 1024 * 1024, "HCA PCM 输出超过 1 GiB 上限");

    if let Some((key, subkey)) = key {
        decoder.set_encryption_key(key, u64::from(subkey));
        decoder.validate_key(8).context("HCA 密钥错误或音频块已损坏")?;
    }

    let mut output = Vec::with_capacity(channels);
    for _ in 0..channels {
        let mut channel = Vec::new();
        channel.try_reserve_exact(frames).context("无法分配 HCA PCM 缓冲区")?;
        output.push(channel);
    }

    for block in 0..info.block_count {
        if block % 32 == 0 {
            task.check()?;
        }
        let (samples, count) = decoder.decode_frame().with_context(|| format!("HCA 第 {} 块解码失败", block + 1))?;
        let needed = count.checked_mul(channels).context("HCA 块采样数溢出")?;
        ensure!(needed <= samples.len(), "HCA 解码器返回的采样数不足");
        for frame in samples[..needed].chunks_exact(channels) {
            for (channel, &sample) in output.iter_mut().zip(frame) {
                channel.push(sample);
            }
        }
    }
    ensure!(output.iter().all(|channel| channel.len() == frames), "HCA 输出帧数与文件头不一致");

    Ok((Audio { rate: info.sampling_rate, channels: output, loop_range: None }, "CRI HCA (Rust)".to_owned()))
}
