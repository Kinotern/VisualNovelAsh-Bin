//! 样本里的 MPEG 视频基本流（`.m1v`）：vnab-media 的解码器打开时扫出的索引（帧数 ÷ 帧率）就是时长，
//! 解出的帧数与索引一致，跳到 60% 后第一帧在目标之前、离目标不超过一个图组。最小、中间、最大的各取一个。
//!
//! 不带索引时 FFmpeg 对这类流按码率估时长（样本里 1 秒的影片报 0.008 秒），按时间跳转落在开头——所以索引是必要的。

use std::io::Read;

use vnab_media::video::{Decoder, EsIndex, Item};

#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn es_samples() {
    let mut found = Vec::new();
    for g in crate::samples::games() {
        let mut dirs = vec![(g, 0)];
        while let Some((dir, depth)) = dirs.pop() {
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let (path, Ok(meta)) = (e.path(), e.metadata()) else { continue };
                if meta.is_dir() {
                    if depth < 2 && !path.ends_with("workplace") {
                        dirs.push((path, depth + 1));
                    }
                    continue;
                }
                let mut head = [0u8; 4];
                if std::fs::File::open(&path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && EsIndex::applies(&head) {
                    found.push((meta.len(), path));
                }
            }
        }
    }
    found.sort();
    assert!(!found.is_empty(), "样本里没找到视频基本流");
    let picks: std::collections::BTreeSet<usize> = [0, found.len() / 2, found.len() - 1].into_iter().collect();
    for k in picks {
        let (len, path) = &found[k];
        let mut d = Decoder::open(Box::new(std::fs::File::open(path).unwrap()), 48_000, 2).unwrap();
        let index = d.es_index().cloned().unwrap_or_else(|| panic!("{}: 没扫出索引", path.display()));
        assert!((d.info.seconds - index.seconds()).abs() < 1e-9 && d.info.seconds > 0.2, "{}: {:?}", path.display(), d.info);
        let mut decoded = 0u64;
        while let Some(item) = d.next_item().unwrap() {
            decoded += u64::from(matches!(item, Item::Video { .. }));
        }
        assert_eq!(decoded, index.frames, "{}", path.display());
        let target = index.seconds() * 0.6;
        d.seek(target).unwrap();
        let (mut first, mut last, mut after) = (None, 0.0, 0u64);
        while let Some(item) = d.next_item().unwrap() {
            if let Item::Video { pts, .. } = item {
                first.get_or_insert(pts);
                assert!(pts >= last, "{}", path.display());
                last = pts;
                after += 1;
            }
        }
        let first = first.unwrap_or_else(|| panic!("{}: 跳转后没解出画面", path.display()));
        let (_, at) = index.point(target);
        assert!((first - at as f64 / index.fps).abs() < 1e-9 && first <= target, "{}: {first} / {target}", path.display());
        // 跳转点之后的帧一帧不少（开头引用上一个图组的 B 帧解码器会丢掉，最多 3 帧）。
        assert!(after + 3 >= index.frames - at && after <= index.frames - at, "{}: {after} / {}", path.display(), index.frames - at);
        eprintln!(
            "{} {len} 字节：{} 帧 {:.3} fps = {:.2} 秒，{} 个可跳位置；跳到 {target:.2} 秒 → 从 {first:.2} 秒起解出 {after} 帧",
            path.display(),
            index.frames,
            index.fps,
            index.seconds(),
            index.points.len()
        );
    }
}
