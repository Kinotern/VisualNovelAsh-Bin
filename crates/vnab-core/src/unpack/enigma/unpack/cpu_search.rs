//! 多核 CPU 节盐值枚举（4 路交错 RC4 KSA + LZ 前缀预筛 + CRC-32 + 全节复核），接入 [`crate::Task`] 进度与取消。

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result, ensure};

use super::extract::StoredSection;
use super::search::{SearchHit, UINT32_END, verify};
use crate::Task;
use crate::log::{Cat, Line};
use crate::unpack::enigma::common::{
    codec,
    crypto::{Rc4, SectionProbe},
};

const CHUNK: u64 = 4096;

#[cfg(test)]
pub(crate) fn screen_matches(section: &StoredSection, cipher: Rc4) -> bool {
    screen_matches_with_task(section, cipher, &Task::silent())
}

fn screen_matches_with_task(section: &StoredSection, mut cipher: Rc4, task: &Task) -> bool {
    let data = &section.ciphertext;
    let mut prefix = [0u8; 64];
    let length = data.len().min(prefix.len());
    let first = length.min(8);
    for (out, &byte) in prefix[..first].iter_mut().zip(data) {
        *out = cipher.byte(byte);
    }
    if section.descriptor.flags & 1 != 0 && !codec::plausible_prefix(&prefix[..first], data.len(), section.descriptor.expanded_size) {
        return false;
    }
    for (out, &byte) in prefix[first..length].iter_mut().zip(&data[first..]) {
        *out = cipher.byte(byte);
    }
    if section.descriptor.flags & 1 != 0 && !codec::plausible_prefix(&prefix[..length], data.len(), section.descriptor.expanded_size) {
        return false;
    }
    let mut crc = crc32fast::Hasher::new();
    crc.update(&prefix[..length]);
    let mut block = [0u8; 256];
    for (index, chunk) in data[length..].chunks(block.len()).enumerate() {
        if index & 255 == 0 && task.is_cancelled() {
            return false;
        }
        for (out, &byte) in block.iter_mut().zip(chunk) {
            *out = cipher.byte(byte);
        }
        crc.update(&block[..chunk.len()]);
    }
    crc.finalize() == section.descriptor.crc32
}

pub fn search(sections: &[StoredSection], screen: &StoredSection, task: &Task) -> Result<SearchHit> {
    let threads = thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let backend = trf!("CPU（{threads} 线程）", "CPU ({threads} threads)");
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
    let total_units = UINT32_END >> 20; // 以 Mi 为单位上报进度条，避免 UI 频繁刷新
    task.stage(tr!("搜索 Enigma 节密钥盐值（CPU）", "Searching Enigma section salt (CPU)"), total_units);

    let (found, checked) = find(sections, screen, 0..UINT32_END, threads, task, started)?;
    task.check()?;
    let salt = found.context(tr!("全 32 位盐值空间均未通过节 CRC-32 与 LZ 校验", "no salt passed section CRC-32 and LZ verification"))?;
    let elapsed = started.elapsed().as_secs_f64();
    Ok(SearchHit { salt, backend, elapsed_secs: elapsed, checked })
}

pub(crate) fn find(
    sections: &[StoredSection], screen: &StoredSection, range: Range<u64>, threads: usize, task: &Task, started: Instant,
) -> Result<(Option<u32>, u64)> {
    task.check()?;
    ensure!(range.start <= range.end && range.end <= UINT32_END, "invalid CPU salt range");
    ensure!(threads > 0, "CPU salt search requires at least one worker");
    ensure!(!sections.is_empty(), "no sections to verify");
    ensure!(
        screen.descriptor.flags & 8 != 0 && !screen.ciphertext.is_empty() && screen.ciphertext.len() == screen.descriptor.packed_size,
        "CPU probe requires a nonempty RC4 section with matching stored length"
    );
    let probe = SectionProbe::new(screen.descriptor.seed);
    let next = AtomicU64::new(range.start);
    let found = AtomicU64::new(UINT32_END);
    let checked = AtomicU64::new(0);
    let reported_mi = AtomicU64::new(0);
    let cancelled = AtomicBool::new(false);

    thread::scope(|scope| {
        for _ in 0..threads {
            let (probe, next, found, checked, reported_mi, cancelled) = (&probe, &next, &found, &checked, &reported_mi, &cancelled);
            let end = range.end;
            scope.spawn(move || {
                let _task_scope = crate::unpack::enigma::devirt::budget::task_scope(task);
                while found.load(Ordering::Relaxed) == UINT32_END && !cancelled.load(Ordering::Relaxed) {
                    if task.is_cancelled() {
                        cancelled.store(true, Ordering::Relaxed);
                        break;
                    }
                    let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                    if start >= end {
                        break;
                    }
                    let stop = (start + CHUNK).min(end);
                    let mut value = start;
                    while value + 4 <= stop {
                        if (value - start) & 255 == 0 {
                            if found.load(Ordering::Relaxed) != UINT32_END || cancelled.load(Ordering::Relaxed) {
                                checked.fetch_add(value - start, Ordering::Relaxed);
                                return;
                            }
                            if task.is_cancelled() {
                                cancelled.store(true, Ordering::Relaxed);
                                checked.fetch_add(value - start, Ordering::Relaxed);
                                return;
                            }
                        }
                        for (lane, cipher) in probe.ciphers(value as u32).into_iter().enumerate() {
                            let salt = (value + lane as u64) as u32;
                            if screen_matches_with_task(screen, cipher, task) && verify(sections, Some(salt), task).is_ok() {
                                checked.fetch_add(value - start + lane as u64 + 1, Ordering::Relaxed);
                                found.store(u64::from(salt), Ordering::Relaxed);
                                return;
                            }
                        }
                        value += 4;
                    }
                    for value in value..stop {
                        if found.load(Ordering::Relaxed) != UINT32_END || cancelled.load(Ordering::Relaxed) {
                            checked.fetch_add(value - start, Ordering::Relaxed);
                            return;
                        }
                        let salt = value as u32;
                        if screen_matches_with_task(screen, probe.cipher(salt), task) && verify(sections, Some(salt), task).is_ok() {
                            checked.fetch_add(value - start + 1, Ordering::Relaxed);
                            found.store(value, Ordering::Relaxed);
                            return;
                        }
                        if task.is_cancelled() {
                            cancelled.store(true, Ordering::Relaxed);
                            checked.fetch_add(value - start + 1, Ordering::Relaxed);
                            return;
                        }
                    }
                    let done = checked.fetch_add(stop - start, Ordering::Relaxed) + (stop - start);
                    // 每推进 16 Mi 更新一次任务条与速率，避免锁竞争
                    let cur_mi = done >> 20;
                    let prev_mi = reported_mi.load(Ordering::Relaxed);
                    if cur_mi >= prev_mi + 16 && reported_mi.compare_exchange(prev_mi, cur_mi, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                        task.advance(cur_mi - prev_mi);
                        let secs = started.elapsed().as_secs_f64().max(1e-3);
                        let mps = done as f64 / secs / 1_000_000.0;
                        task.detail(format!("{mps:.1} M/s"));
                    }
                }
            });
        }
    });

    task.check()?;
    let total_checked = checked.load(Ordering::Relaxed);
    task.advance((total_checked >> 20).saturating_sub(reported_mi.load(Ordering::Relaxed)));
    let salt = found.load(Ordering::Relaxed);
    Ok(((salt != UINT32_END).then_some(salt as u32), total_checked))
}

#[cfg(test)]
#[path = "../../../../test/enigma/search.rs"]
mod tests;
