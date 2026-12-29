//! Ordinary generated ScriptableObject tables, recovered from field metadata.
use super::{binary::Reader, graph};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use vnab_core::Task;
use vnab_unity_browser::{gallery::UnityGallery, game::Parsed};
#[derive(Clone, Copy)]
enum Kind {
    Text,
    Int,
    Float,
    Bool,
}
const SCHEMAS: &[(&str, &[(&str, Kind)])] = &[
    ("Base", &[("名稱", Kind::Text), ("數值", Kind::Text), ("說明", Kind::Text)]),
    (
        "NightEvent",
        &[
            ("cg編號", Kind::Text),
            ("觸發時間", Kind::Text),
            ("好感值", Kind::Text),
            ("清醒度", Kind::Text),
            ("女f", Kind::Text),
            ("男f", Kind::Text),
            ("部位道具編號", Kind::Text),
            ("重複方式", Kind::Text),
            ("劇情編號", Kind::Text),
            ("組別", Kind::Text),
            ("操作", Kind::Text),
            ("備註", Kind::Text),
        ],
    ),
    (
        "ActionSuccess",
        &[
            ("互動部位", Kind::Text),
            ("清醒度", Kind::Text),
            ("好感度", Kind::Text),
            ("女f變化", Kind::Text),
            ("切換表情", Kind::Text),
            ("對話編號", Kind::Text),
            ("首次觸發編號", Kind::Text),
            ("備註", Kind::Text),
        ],
    ),
    ("ActionTrigger", &[("互動部位", Kind::Text), ("對話編號", Kind::Text), ("內容", Kind::Text)]),
    ("VOSE", &[("清醒度", Kind::Text), ("女f", Kind::Text), ("待機語音", Kind::Text), ("道具語音", Kind::Text), ("雙道具語音", Kind::Text)]),
    ("Allow", &[("條件", Kind::Text), ("興趣值", Kind::Text), ("女f", Kind::Text), ("部位", Kind::Text), ("額外", Kind::Text), ("備註", Kind::Text)]),
    (
        "Item",
        &[
            ("物品名稱", Kind::Text),
            ("價值", Kind::Int),
            ("類型", Kind::Text),
            ("貨架", Kind::Text),
            ("出現條件", Kind::Text),
            ("說明文", Kind::Text),
            ("備註", Kind::Text),
        ],
    ),
    ("Force", &[("物品名稱", Kind::Text), ("類型", Kind::Text), ("屬性", Kind::Text), ("值", Kind::Text), ("備註", Kind::Text)]),
    (
        "Game",
        &[
            ("動作名稱", Kind::Text),
            ("人成功機率", Kind::Float),
            ("貓成功機率", Kind::Float),
            ("開放道具", Kind::Text),
            ("人動圖演出1", Kind::Text),
            ("人動圖演出2", Kind::Text),
            ("貓動圖演出1", Kind::Text),
            ("貓動圖演出2", Kind::Text),
            ("備註", Kind::Text),
        ],
    ),
    (
        "KickFromBed",
        &[("類別", Kind::Text), ("好感值", Kind::Text), ("興趣值", Kind::Text), ("女f", Kind::Text), ("對話編號", Kind::Text), ("表情", Kind::Text)],
    ),
    ("CharacterMoodFace", &[("心情", Kind::Text), ("好感度", Kind::Text), ("表情", Kind::Text), ("dialogueid", Kind::Text), ("狀態", Kind::Text)]),
    (
        "FeelPoint",
        &[
            ("好感值", Kind::Text),
            ("興趣值", Kind::Text),
            ("女f", Kind::Text),
            ("互動區", Kind::Text),
            ("女f大量增加部位數量", Kind::Int),
            ("女f小量增加部位數量", Kind::Int),
            ("女f大量減少部位數量", Kind::Int),
            ("女f小量減少部位數量", Kind::Int),
            ("清醒度變化", Kind::Int),
        ],
    ),
    ("CheckPoint", &[("好感值", Kind::Text), ("興趣值", Kind::Text), ("女f", Kind::Text), ("劇情編號", Kind::Text)]),
    (
        "DialogueTrigger",
        &[
            ("名稱", Kind::Text),
            ("發生時機代號", Kind::Text),
            ("發生日數", Kind::Text),
            ("體力", Kind::Text),
            ("好感", Kind::Text),
            ("興趣", Kind::Text),
            ("心情", Kind::Text),
            ("敏感", Kind::Text),
            ("精力", Kind::Text),
            ("狀態", Kind::Text),
            ("對話標籤", Kind::Text),
            ("前置事件", Kind::Text),
            ("機率", Kind::Text),
            ("性經驗", Kind::Text),
            ("end2通關", Kind::Text),
            ("單次事件", Kind::Bool),
            ("組別", Kind::Text),
            ("備註", Kind::Text),
        ],
    ),
    ("CharacterPosition", &[("時間", Kind::Text), ("機率", Kind::Text), ("狀態", Kind::Text)]),
    (
        "Chat",
        &[
            ("話題編號", Kind::Text),
            ("顯示", Kind::Text),
            ("開放期限", Kind::Text),
            ("前置對話", Kind::Text),
            ("開放好感度", Kind::Text),
            ("效果", Kind::Text),
            ("類型", Kind::Text),
            ("組別", Kind::Text),
            ("是否重複", Kind::Text),
            ("內容概述", Kind::Text),
        ],
    ),
    (
        "Work",
        &[
            ("地點", Kind::Text),
            ("工作日早上", Kind::Float),
            ("工作日下午", Kind::Float),
            ("工作日晚上", Kind::Float),
            ("假日早上", Kind::Float),
            ("假日下午", Kind::Float),
            ("假日晚上", Kind::Float),
        ],
    ),
    ("ActionFailed", &[("好感度", Kind::Text), ("對話編號", Kind::Text), ("表情", Kind::Text)]),
];
#[derive(Clone, Debug)]
pub(super) struct Row(pub BTreeMap<String, String>);
impl Row {
    pub fn get(&self, key: &str) -> &str {
        self.0.get(key).map_or("", String::as_str)
    }
}
#[derive(Clone, Debug)]
pub(super) struct Table {
    pub rows: Vec<Row>,
    pub origin: String,
}
#[derive(Clone, Debug, Default)]
pub(super) struct Tables(pub BTreeMap<String, Table>);
fn rows(r: &mut Reader<'_>, schema: &[(&str, Kind)]) -> Result<Vec<Row>> {
    let n = r.count(schema.len() * 4)?;
    ensure!(n <= 16384, "game table exceeds row limit");
    let mut rows = Vec::new();
    for _ in 0..n {
        let mut fields = BTreeMap::new();
        for (key, kind) in schema {
            let text = match kind {
                Kind::Text => r.string()?,
                Kind::Int => r.i32()?.to_string(),
                Kind::Float => r.f32()?.to_string(),
                Kind::Bool => {
                    let v = r.u8()? != 0;
                    r.align()?;
                    v.to_string()
                }
            };
            fields.insert((*key).to_owned(), text);
        }
        rows.push(Row(fields));
    }
    Ok(rows)
}
impl Tables {
    pub fn read(raw: &UnityGallery, task: &Task) -> Result<Self> {
        let mut out = Self::default();
        for source in &raw.sources {
            if !source.parsed.path.file_name().is_some_and(|n| n == "resources.assets") {
                continue;
            }
            out.absorb(&source.parsed, task)?;
        }
        Ok(out)
    }
    fn absorb(&mut self, parsed: &std::sync::Arc<Parsed>, task: &Task) -> Result<()> {
        for object in &parsed.ser.objects {
            task.check()?;
            if !parsed.ser.type_of(object).is_some_and(|t| t.class_id == 114) {
                continue;
            }
            let mut r = Reader::new(parsed.ser.object_bytes(&parsed.data, object)?);
            let (_, _, script) = r.mono()?;
            let name = graph::script_name(parsed, script)?;
            let Some((_, schema)) = SCHEMAS.iter().find(|(n, _)| *n == name) else { continue };
            r.string()?;
            r.string()?;
            rows(&mut r, schema)?;
            let list = rows(&mut r, schema)?;
            r.finish().with_context(|| format!("{name} table layout mismatch"))?;
            let table = Table { rows: list, origin: format!("resources.assets#{} / {name}.dataList", object.path_id) };
            ensure!(self.0.insert(name.clone(), table).is_none(), "ambiguous game table {name}");
        }
        Ok(())
    }
    pub fn get(&self, name: &str) -> Result<&Table> {
        self.0.get(name).with_context(|| format!("game table {name} missing"))
    }
    pub fn base(&self, key: &str) -> Result<&str> {
        self.get("Base")?.rows.iter().find(|r| r.get("名稱") == key).map(|r| r.get("數值")).with_context(|| format!("base setting {key} missing"))
    }
}
