//! PL10 / AN21 差分帧的交错游程编码（与 BMR 的 RLE 阶段相同）。
//!
//! 数据按 `step` 条通道交错；每条通道独立编码：一个值紧跟着重复出现时，后面跟“再重复几次”
//! （一字节；高位置位时两字节：`((b & 0x7F) << 8) + 128 + next`，最多 32895）。

use anyhow::{Result, bail};

const MAX_RUN: usize = 0x7F * 256 + 255 + 128;

pub fn decode(input: &[u8], size: usize, step: usize) -> Result<Vec<u8>> {
    if step == 0 {
        bail!("{}", tr!("RLE 通道数为 0", "RLE channel count is 0"));
    }
    let mut out = vec![0u8; size];
    let mut src = 0;
    let mut next = || -> Result<u8> {
        let Some(&b) = input.get(src) else { bail!("{}", tr!("RLE 数据意外结束", "RLE data ended unexpectedly")) };
        src += 1;
        Ok(b)
    };
    for lane in 0..step.min(size) {
        let mut prev = next()?;
        out[lane] = prev;
        let mut at = lane + step;
        while at < size {
            let mut cur = next()?;
            out[at] = cur;
            at += step;
            if cur == prev {
                let mut n = usize::from(next()?);
                if n & 0x80 != 0 {
                    n = ((n & 0x7F) << 8) + 128 + usize::from(next()?);
                }
                for _ in 0..n {
                    let Some(slot) = out.get_mut(at) else {
                        bail!("{}", trf!("RLE 游程超出这一帧（第 {lane} 条通道）", "RLE run exceeds the frame (lane {lane})"))
                    };
                    *slot = cur;
                    at += step;
                }
                if at < size {
                    cur = next()?;
                    out[at] = cur;
                    at += step;
                }
            }
            prev = cur;
        }
    }
    if src != input.len() {
        let left = input.len() - src;
        bail!("{}", tr!(format!("RLE 数据解完还剩 {left} 字节"), format!("{left} {} left after the RLE data", vnab_core::log::noun(left, "bytes"))));
    }
    Ok(out)
}

/// 编码。超长的游程拆成多段（YaneKit 在游程超过 32767 时直接报错，大面积相同的差分帧因此回封失败）。
pub fn encode(data: &[u8], step: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4);
    for lane in 0..step.min(data.len()) {
        let values: Vec<u8> = data[lane..].iter().step_by(step).copied().collect();
        out.push(values[0]);
        let mut prev = values[0];
        let mut i = 1;
        while i < values.len() {
            let cur = values[i];
            i += 1;
            out.push(cur);
            if cur != prev {
                prev = cur;
                continue;
            }
            let mut run = 0;
            while i < values.len() && values[i] == cur && run < MAX_RUN {
                run += 1;
                i += 1;
            }
            if run < 128 {
                out.push(run as u8);
            } else {
                let n = run - 128;
                out.push(0x80 | (n >> 8) as u8);
                out.push(n as u8);
            }
            let mut last = cur;
            if i < values.len() {
                last = values[i];
                i += 1;
                out.push(last);
            }
            prev = last;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip() {
        let mut data = vec![0u8; 300_000];
        data[1000] = 5;
        data[1001] = 5;
        data[200_000..200_100].iter_mut().for_each(|b| *b = 9);
        for step in [1, 3, 4] {
            let enc = super::encode(&data, step);
            assert_eq!(super::decode(&enc, data.len(), step).unwrap(), data, "step {step}");
        }
    }

    /// 游程越界、输入没用完、输入不够：都报错。
    #[test]
    fn bad_data_is_an_error() {
        assert_eq!(super::decode(&[1, 1, 1, 2], 4, 1).unwrap(), [1, 1, 1, 2]);
        assert!(super::decode(&[1, 1, 5], 4, 1).is_err());
        assert!(super::decode(&[1, 1, 1, 2, 0], 4, 1).is_err());
        assert!(super::decode(&[1, 1, 1], 4, 1).is_err());
    }
}
