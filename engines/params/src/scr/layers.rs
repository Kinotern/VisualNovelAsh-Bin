//! `[LAYER]` 之后的图层数据：若干图层组，每组 `u8 记录数` 加若干记录。
//!
//! ```text
//! u16 记录大小（含本字段）
//! i32 item     Pattern.layer_sets 的下标（-1 为空）
//! u8  layer    图层号
//! i16 x, y
//! u8  flags    只有“长记录”有（大小 = 14 + 4n）；BB 01～05 是短记录（大小 = 13 + 4n）
//! i8  filter
//! u8  n, u32[n] 滤镜参数
//! ```
//!
//! 长短由主程序的版本决定（脚本头、params.dat 里没有），但每条记录写着自己的大小，两种布局除以 4 的余数不同（1 / 2），
//! 参数个数又要和大小对上，所以每条都认得定；一个脚本里两种混着就报错。`[LAYER]` 偏移表要正好按顺序指向首尾相接的各组、
//! 数据恰好用完，对不上报错。

use anyhow::{Result, bail};

use crate::io::{Reader, Writer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerRecord {
    pub item: i32,
    pub layer: u8,
    pub x: i16,
    pub y: i16,
    /// 长记录才有。
    pub flags: Option<u8>,
    pub filter: i8,
    pub args: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LayerGroup {
    pub records: Vec<LayerRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LayerData {
    pub groups: Vec<LayerGroup>,
}

fn same_form(groups: &[LayerGroup]) -> Result<()> {
    let mut forms = groups.iter().flat_map(|g| &g.records).map(|r| r.flags.is_some());
    let first = forms.next();
    if forms.any(|f| Some(f) != first) {
        bail!("{}", tr!("图层记录里长（有 flags）短（没有 flags）两种布局混着", "layer records mix the long (with flags) and short (without flags) forms"));
    }
    Ok(())
}

impl LayerData {
    pub fn parse(offsets: &[u32], data: &[u8]) -> Result<Self> {
        let groups = parse_groups(offsets, data)?;
        same_form(&groups)?;
        Ok(Self { groups })
    }

    /// 生成偏移表与数据。
    pub fn build(&self) -> Result<(Vec<u32>, Vec<u8>)> {
        same_form(&self.groups)?;
        let mut w = Writer::new();
        let mut offsets = Vec::with_capacity(self.groups.len());
        for (g, group) in self.groups.iter().enumerate() {
            offsets.push(u32::try_from(w.len())?);
            w.len_u8(group.records.len(), &trf!("图层组 G{g} 的记录数", "record count of layer group G{g}"))?;
            for rec in &group.records {
                let size = 13 + usize::from(rec.flags.is_some()) + 4 * rec.args.len();
                w.len_u16(size, tr!("图层记录大小", "layer record size"))?;
                w.i32(rec.item);
                w.u8(rec.layer);
                w.i16(rec.x);
                w.i16(rec.y);
                if let Some(f) = rec.flags {
                    w.u8(f);
                }
                w.u8(rec.filter as u8);
                w.len_u8(rec.args.len(), tr!("滤镜参数数", "filter argument count"))?;
                rec.args.iter().for_each(|&a| w.u32(a));
            }
        }
        Ok((offsets, w.finish()))
    }
}

fn parse_groups(offsets: &[u32], data: &[u8]) -> Result<Vec<LayerGroup>> {
    let mut r = Reader::new(data);
    let mut groups = Vec::with_capacity(offsets.len());
    for &offset in offsets {
        if offset as usize != r.pos() {
            bail!("{}", trf!("偏移表不是首尾相接的顺序", "Offset table is not contiguous"));
        }
        let n = r.u8()?;
        let mut records = Vec::with_capacity(usize::from(n));
        for _ in 0..n {
            let start = r.pos();
            let size = usize::from(r.u16()?);
            let long = match size % 4 {
                1 => false,
                2 => true,
                _ => bail!("{}", trf!("记录大小 {size} 不属于任何布局", "Record size {size} matches no known layout")),
            };
            let (item, layer, x, y) = (r.i32()?, r.u8()?, r.i16()?, r.i16()?);
            let flags = if long { Some(r.u8()?) } else { None };
            let (filter, k) = (r.i8()?, usize::from(r.u8()?));
            let args = (0..k).map(|_| r.u32()).collect::<Result<_>>()?;
            if r.pos() - start != size {
                bail!("{}", trf!("记录大小与参数个数不符", "Record size does not match the argument count"));
            }
            records.push(LayerRecord { item, layer, x, y, flags, filter, args });
        }
        groups.push(LayerGroup { records });
    }
    if !r.is_end() {
        bail!("{}", trf!("图层数据末尾有多余字节", "Trailing bytes at the end of layer data"));
    }
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(flags: Option<u8>, args: Vec<u32>) -> LayerRecord {
        LayerRecord { item: 3, layer: 1, x: -2, y: 5, flags, filter: -1, args }
    }

    /// 两种布局各自往返；一个脚本里混着、偏移表不连着、末尾多出字节都报错。
    #[test]
    fn both_forms_and_errors() {
        for flags in [None, Some(7)] {
            let d = LayerData { groups: vec![LayerGroup { records: vec![rec(flags, vec![]), rec(flags, vec![1, 2])] }, LayerGroup::default()] };
            let (offsets, data) = d.build().unwrap();
            assert_eq!(LayerData::parse(&offsets, &data).unwrap(), d);
            assert!(LayerData::parse(&[0], &data).is_err());
            assert!(LayerData::parse(&[offsets[0], offsets[1] + 1], &data).is_err());
            let mut bad = data.clone();
            bad[1] = 15; // 记录大小不属于任何布局
            assert!(LayerData::parse(&offsets, &bad).is_err());
        }
        let mixed = LayerData { groups: vec![LayerGroup { records: vec![rec(None, vec![]), rec(Some(0), vec![])] }] };
        assert!(mixed.build().is_err());
        // 两条各自合法、布局不同的记录。
        let (_, short) = LayerData { groups: vec![LayerGroup { records: vec![rec(None, vec![])] }] }.build().unwrap();
        let (_, long) = LayerData { groups: vec![LayerGroup { records: vec![rec(Some(0), vec![])] }] }.build().unwrap();
        let data = [&short[..], &long[..]].concat();
        assert!(LayerData::parse(&[0, short.len() as u32], &data).is_err());
    }
}
