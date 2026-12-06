//! Adobe XMP（RDF/XML）零依赖结构化解析器：
//! 将 PNG `iTXt`（`XML:com.adobe.xmp`）、JPEG `APP1`、WebP `XMP `、PSD `1060` 中的 XMP 包
//! 完整拆解为可读的结构化字段（制作软件、时间、色彩模式、ICC 配置、文档 ID、派生来源、编辑历史、文字图层及全部自定义字段），
//! 不向检视面板输出原始 XML，同时保留全部非空语义信息。

use vnab_core::inspect::{InspectReport, MetaSection};

const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 4096;

/// 判断文本内容是否像一个 Adobe XMP / RDF XML 包。
#[must_use]
pub fn looks_like_xmp(text: &str) -> bool {
    let head = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
    head.starts_with("<?xpacket") || head.starts_with("<x:xmpmeta") || head.starts_with("<rdf:RDF")
}

/// 将一段 XMP XML 文本结构化解析并写入 `sec`（同时在 `rep.dpi` 为空时补充 `tiff:XResolution`/`YResolution`）。
/// 返回是否解析出了至少一条有效元数据。
pub fn parse_xmp_into(xml: &str, sec: &mut MetaSection, rep: &mut InspectReport) -> bool {
    let nodes = parse_xml(xml);
    if nodes.is_empty() {
        return false;
    }
    let before = sec.rows.len();
    let mut tiff_xres: Option<f64> = None;
    let mut tiff_yres: Option<f64> = None;
    let mut tiff_unit: Option<u32> = None;

    walk_nodes(&nodes, sec, &mut tiff_xres, &mut tiff_yres, &mut tiff_unit);

    if rep.dpi.is_none()
        && let (Some(x), Some(y)) = (tiff_xres, tiff_yres)
        && x > 0.0
        && y > 0.0
    {
        match tiff_unit {
            Some(3) => rep.dpi = Some((x * 2.54, y * 2.54)),
            Some(2) | None => rep.dpi = Some((x, y)),
            _ => {}
        }
    }
    sec.rows.len() > before
}

fn walk_nodes(nodes: &[XmlNode], sec: &mut MetaSection, tx: &mut Option<f64>, ty: &mut Option<f64>, tu: &mut Option<u32>) {
    for node in nodes {
        let local = local_name(&node.name);
        if local.eq_ignore_ascii_case("xmpmeta") {
            for (k, v) in &node.attrs {
                if local_name(k).eq_ignore_ascii_case("xmptk") {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        sec.push_detail(tr!("XMP 工具包", "XMP toolkit"), trimmed, k.clone());
                    }
                }
            }
            walk_nodes(&node.children, sec, tx, ty, tu);
        } else if local.eq_ignore_ascii_case("Description") {
            extract_description(node, sec, tx, ty, tu);
        } else {
            walk_nodes(&node.children, sec, tx, ty, tu);
        }
    }
}

fn extract_description(desc: &XmlNode, sec: &mut MetaSection, tx: &mut Option<f64>, ty: &mut Option<f64>, tu: &mut Option<u32>) {
    // 1. `<rdf:Description ...>` 上的属性形式字段。
    for (k, v) in &desc.attrs {
        if is_xml_plumbing_attr(k) {
            continue;
        }
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        record_tiff_dpi(k, val, tx, ty, tu);
        push_scalar(sec, k, val);
    }

    // 2. `<rdf:Description>` 的子元素形式字段。
    for child in &desc.children {
        if let Some(container) = rdf_container_child(child) {
            extract_container(&child.name, container, sec);
            continue;
        }
        // 嵌套结构体（如 `<xmpMM:DerivedFrom .../>` 或 `<rdf:Description>` 子对象）。
        let own_attrs: Vec<(&str, &str)> =
            child.attrs.iter().filter(|(k, v)| !is_xml_plumbing_attr(k) && !v.trim().is_empty()).map(|(k, v)| (k.as_str(), v.trim())).collect();
        if !child.children.is_empty() || !own_attrs.is_empty() {
            extract_struct(&child.name, &own_attrs, &child.children, sec);
            continue;
        }
        let val = child.text.trim();
        if !val.is_empty() {
            record_tiff_dpi(&child.name, val, tx, ty, tu);
            push_scalar(sec, &child.name, val);
        }
    }
}

fn extract_container(prop_name: &str, container: &XmlNode, sec: &mut MetaSection) {
    let items: Vec<&XmlNode> = container.children.iter().filter(|c| local_name(&c.name).eq_ignore_ascii_case("li")).collect();
    if items.is_empty() {
        return;
    }

    // 特化处理：编辑历史 `xmpMM:History`
    if prop_name.eq_ignore_ascii_case("xmpMM:History") || local_name(prop_name).eq_ignore_ascii_case("History") {
        for (idx, li) in items.iter().enumerate() {
            let fields = collect_node_fields(li);
            if fields.is_empty() {
                let t = li.text.trim();
                if !t.is_empty() {
                    sec.push(trf!("编辑历史 #{}", "History #{}", idx + 1), t);
                }
                continue;
            }
            let get = |name: &str| fields.iter().find(|(k, _)| local_name(k).eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
            let mut summary = Vec::new();
            if let Some(act) = get("action") {
                summary.push(act.to_owned());
            }
            if let Some(when) = get("when") {
                summary.push(format_iso_time(when));
            }
            if let Some(agent) = get("softwareAgent") {
                summary.push(agent.to_owned());
            }
            if let Some(changed) = get("changed")
                && summary.len() < 3
            {
                summary.push(changed.to_owned());
            }
            let detail = fields.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n");
            let val = if summary.is_empty() { compact_fields(&fields) } else { summary.join(" · ") };
            sec.push_detail(trf!("编辑历史 #{}", "History #{}", idx + 1), val, detail);
        }
        return;
    }

    // 特化处理：Photoshop 文字图层 `photoshop:TextLayers`
    if prop_name.eq_ignore_ascii_case("photoshop:TextLayers") || local_name(prop_name).eq_ignore_ascii_case("TextLayers") {
        for (idx, li) in items.iter().enumerate() {
            let fields = collect_node_fields(li);
            let get = |name: &str| fields.iter().find(|(k, _)| local_name(k).eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
            let lname = get("LayerName").unwrap_or_default();
            let ltext = get("LayerText").unwrap_or_default();
            let full = if lname.is_empty() { ltext.to_owned() } else { format!("{lname}: {ltext}") };
            let compact = collapse_line(&full, 120);
            let detail = format!("{prop_name}[{idx}]\n{full}");
            sec.push_detail(trf!("文字图层 #{}", "Text layer #{}", idx + 1), compact, detail);
        }
        return;
    }

    // 特化处理：文档祖先 `photoshop:DocumentAncestors`
    if prop_name.eq_ignore_ascii_case("photoshop:DocumentAncestors") || local_name(prop_name).eq_ignore_ascii_case("DocumentAncestors") {
        let mut ids: Vec<String> = Vec::new();
        for li in &items {
            let fields = collect_node_fields(li);
            if let Some((_, v)) = fields.iter().find(|(k, _)| local_name(k).eq_ignore_ascii_case("AncestorID")) {
                ids.push(v.clone());
            } else {
                let t = li.text.trim();
                if !t.is_empty() {
                    ids.push(t.to_owned());
                }
            }
        }
        if ids.len() == 1 {
            sec.push_detail(tr!("文档祖先", "Document ancestor"), ids[0].clone(), prop_name);
        } else if !ids.is_empty() {
            let preview = trf!("{} 项（{} …）", "{} items ({} …)", ids.len(), ids[0]);
            sec.push_detail(tr!("文档祖先", "Document ancestors"), preview, ids.join("\n"));
        }
        return;
    }

    // 特化处理：内嵌缩略图 `xmp:Thumbnails`（避免把 base64 原始编码铺进面板）
    if prop_name.eq_ignore_ascii_case("xmp:Thumbnails") || local_name(prop_name).eq_ignore_ascii_case("Thumbnails") {
        for (idx, li) in items.iter().enumerate() {
            let fields = collect_node_fields(li);
            let get = |name: &str| fields.iter().find(|(k, _)| local_name(k).eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
            let w = get("width").unwrap_or("?");
            let h = get("height").unwrap_or("?");
            let fmt = get("format").unwrap_or("image");
            let b64_len = get("image").map_or(0, str::len);
            let val = format!("{w}×{h} · {fmt} ({b64_len} B base64)");
            let label =
                if items.len() == 1 { tr!("XMP 缩略图", "XMP thumbnail").to_owned() } else { trf!("XMP 缩略图 #{}", "XMP thumbnail #{}", idx + 1) };
            sec.push_detail(label, val, prop_name);
        }
        return;
    }

    // 特化处理：嵌套资源 `xmpMM:Pantry`
    if prop_name.eq_ignore_ascii_case("xmpMM:Pantry") || local_name(prop_name).eq_ignore_ascii_case("Pantry") {
        for (idx, li) in items.iter().enumerate() {
            let fields = collect_node_fields(li);
            if fields.is_empty() {
                continue;
            }
            let detail = fields.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n");
            sec.push_detail(trf!("嵌套资源 #{}", "Pantry #{}", idx + 1), compact_fields(&fields), detail);
        }
        return;
    }

    // 判断是否为纯文本列表（如 `dc:title` / `dc:creator` / `dc:subject` / `dc:rights`）还是结构化对象列表。
    let has_structured = items.iter().any(|li| {
        !li.children.is_empty() || li.attrs.iter().any(|(k, v)| !is_xml_plumbing_attr(k) && !k.eq_ignore_ascii_case("xml:lang") && !v.trim().is_empty())
    });

    if !has_structured {
        let is_alt = local_name(&container.name).eq_ignore_ascii_case("Alt");
        let mut vals = Vec::new();
        for li in &items {
            let t = li.text.trim();
            if t.is_empty() {
                continue;
            }
            if is_alt
                && items.len() > 1
                && let Some((_, lang)) = li.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("xml:lang"))
                && !lang.eq_ignore_ascii_case("x-default")
            {
                vals.push(format!("[{lang}] {t}"));
                continue;
            }
            vals.push(t.to_owned());
        }
        if !vals.is_empty() {
            push_scalar(sec, prop_name, &vals.join(", "));
        }
        return;
    }

    let base_label = friendly_label(prop_name).unwrap_or(prop_name);
    for (idx, li) in items.iter().enumerate() {
        let fields = collect_node_fields(li);
        if fields.is_empty() {
            let t = li.text.trim();
            if !t.is_empty() {
                sec.push_detail(format!("{base_label} #{}", idx + 1), collapse_line(t, 120), prop_name);
            }
        } else {
            let detail = fields.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n");
            sec.push_detail(format!("{base_label} #{}", idx + 1), compact_fields(&fields), detail);
        }
    }
}

fn extract_struct(prop_name: &str, attrs: &[(&str, &str)], children: &[XmlNode], sec: &mut MetaSection) {
    let mut fields: Vec<(String, String)> = attrs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    for ch in children {
        collect_leaf_fields(ch, &mut fields);
    }
    if fields.is_empty() {
        return;
    }
    if prop_name.eq_ignore_ascii_case("xmpMM:DerivedFrom") || local_name(prop_name).eq_ignore_ascii_case("DerivedFrom") {
        let get = |name: &str| fields.iter().find(|(k, _)| local_name(k).eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str());
        let primary = get("documentID").or_else(|| get("originalDocumentID")).or_else(|| get("instanceID")).or_else(|| get("filePath"));
        let val = primary.map_or_else(|| compact_fields(&fields), ToOwned::to_owned);
        let detail = fields.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n");
        sec.push_detail(tr!("派生自", "Derived from"), val, detail);
        return;
    }
    let label = friendly_label(prop_name).unwrap_or(prop_name);
    let detail = fields.iter().map(|(k, v)| format!("{k} = {v}")).collect::<Vec<_>>().join("\n");
    sec.push_detail(label, compact_fields(&fields), detail);
}

fn collect_node_fields(node: &XmlNode) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in &node.attrs {
        if is_xml_plumbing_attr(k) || k.eq_ignore_ascii_case("xml:lang") {
            continue;
        }
        let val = v.trim();
        if !val.is_empty() {
            out.push((k.clone(), val.to_owned()));
        }
    }
    for ch in &node.children {
        collect_leaf_fields(ch, &mut out);
    }
    out
}

fn collect_leaf_fields(node: &XmlNode, out: &mut Vec<(String, String)>) {
    let local = local_name(&node.name);
    if local.eq_ignore_ascii_case("Description") {
        for (k, v) in &node.attrs {
            if !is_xml_plumbing_attr(k) && !v.trim().is_empty() {
                out.push((k.clone(), v.trim().to_owned()));
            }
        }
        for ch in &node.children {
            collect_leaf_fields(ch, out);
        }
        return;
    }
    for (k, v) in &node.attrs {
        if !is_xml_plumbing_attr(k) && !k.eq_ignore_ascii_case("xml:lang") && !v.trim().is_empty() {
            out.push((k.clone(), v.trim().to_owned()));
        }
    }
    if node.children.is_empty() {
        let t = node.text.trim();
        if !t.is_empty() {
            out.push((node.name.clone(), t.to_owned()));
        }
    } else {
        for ch in &node.children {
            collect_leaf_fields(ch, out);
        }
    }
}

fn compact_fields(fields: &[(String, String)]) -> String {
    let mut parts = Vec::new();
    for (k, v) in fields {
        let short_k = local_name(k);
        if short_k.eq_ignore_ascii_case("image") && v.len() > 64 {
            parts.push(format!("{short_k}=<{} B>", v.len()));
        } else {
            parts.push(format!("{short_k}={}", collapse_line(v, 64)));
        }
        if parts.len() >= 4 {
            break;
        }
    }
    if fields.len() > parts.len() {
        parts.push(format!("+{}", fields.len() - parts.len()));
    }
    parts.join(" · ")
}

fn push_scalar(sec: &mut MetaSection, qname: &str, raw_val: &str) {
    let (formatted, extra_detail) = format_value(qname, raw_val);
    let label = friendly_label(qname).unwrap_or(qname);
    let display = collapse_line(&formatted, 140);
    let mut detail_parts = Vec::new();
    if label != qname {
        detail_parts.push(qname.to_owned());
    }
    if let Some(ed) = extra_detail {
        detail_parts.push(ed);
    }
    if display != formatted {
        detail_parts.push(formatted);
    }
    if detail_parts.is_empty() {
        sec.push(label, display);
    } else {
        sec.push_detail(label, display, detail_parts.join("\n"));
    }
}

fn friendly_label(qname: &str) -> Option<&'static str> {
    Some(match qname {
        "x:xmptk" => tr!("XMP 工具包", "XMP toolkit"),
        "xmp:CreatorTool" => tr!("制作软件", "Creator tool"),
        "xmp:CreateDate" => tr!("创建时间", "Created"),
        "xmp:ModifyDate" => tr!("修改时间", "Modified"),
        "xmp:MetadataDate" => tr!("元数据时间", "Metadata date"),
        "xmp:Rating" => tr!("评分", "Rating"),
        "xmp:Label" => tr!("标签", "Label"),
        "dc:format" => tr!("MIME 类型", "MIME format"),
        "dc:title" => tr!("标题", "Title"),
        "dc:creator" => tr!("作者", "Creator"),
        "dc:description" => tr!("描述", "Description"),
        "dc:subject" => tr!("关键词", "Keywords"),
        "dc:rights" => tr!("版权", "Rights"),
        "photoshop:ColorMode" => tr!("色彩模式", "Color mode"),
        "photoshop:ICCProfile" => tr!("ICC 色彩配置", "ICC profile"),
        "photoshop:LegacyIPTCDigest" => tr!("IPTC 摘要", "IPTC digest"),
        "photoshop:DateCreated" => tr!("原始创建日期", "Date created"),
        "photoshop:Credit" => tr!("署名", "Credit"),
        "photoshop:Source" => tr!("来源", "Source"),
        "xmpMM:DocumentID" => tr!("文档 ID", "Document ID"),
        "xmpMM:OriginalDocumentID" => tr!("原始文档 ID", "Original document ID"),
        "xmpMM:InstanceID" => tr!("实例 ID", "Instance ID"),
        "tiff:Orientation" => tr!("方向 (TIFF)", "Orientation (TIFF)"),
        "tiff:XResolution" => tr!("水平分辨率 (TIFF)", "X resolution (TIFF)"),
        "tiff:YResolution" => tr!("垂直分辨率 (TIFF)", "Y resolution (TIFF)"),
        "tiff:ResolutionUnit" => tr!("分辨率单位 (TIFF)", "Resolution unit (TIFF)"),
        "tiff:Make" => tr!("设备厂商 (TIFF)", "Make (TIFF)"),
        "tiff:Model" => tr!("设备型号 (TIFF)", "Model (TIFF)"),
        "tiff:Software" => tr!("软件 (TIFF)", "Software (TIFF)"),
        "exif:PixelXDimension" => tr!("像素宽度 (EXIF)", "Pixel width (EXIF)"),
        "exif:PixelYDimension" => tr!("像素高度 (EXIF)", "Pixel height (EXIF)"),
        "exif:ColorSpace" => tr!("色彩空间 (EXIF)", "Color space (EXIF)"),
        "exif:DateTimeOriginal" => tr!("拍摄/生成时间 (EXIF)", "DateTimeOriginal (EXIF)"),
        "exif:ExifVersion" => tr!("EXIF 版本", "EXIF version"),
        _ => return None,
    })
}

fn format_value(qname: &str, raw: &str) -> (String, Option<String>) {
    match qname {
        "photoshop:ColorMode" => {
            let name = match raw {
                "0" => "Bitmap (0)",
                "1" => "Grayscale (1)",
                "2" => "Indexed (2)",
                "3" => "RGB (3)",
                "4" => "CMYK (4)",
                "7" => "Multichannel (7)",
                "8" => "Duotone (8)",
                "9" => "Lab (9)",
                _ => return (raw.to_owned(), None),
            };
            (name.to_owned(), None)
        }
        "exif:ColorSpace" => {
            let name = match raw {
                "1" => "sRGB (1)",
                "2" => "Adobe RGB (2)",
                "65535" => "Uncalibrated (65535)",
                _ => return (raw.to_owned(), None),
            };
            (name.to_owned(), None)
        }
        "tiff:Orientation" => {
            let name = match raw {
                "1" => tr!("正常 (1)", "Normal (1)"),
                "2" => tr!("水平镜像 (2)", "Mirror horizontal (2)"),
                "3" => tr!("旋转 180° (3)", "Rotate 180° (3)"),
                "4" => tr!("垂直镜像 (4)", "Mirror vertical (4)"),
                "5" => tr!("水平镜像并顺时针 270° (5)", "Mirror H + 270° CW (5)"),
                "6" => tr!("顺时针 90° (6)", "Rotate 90° CW (6)"),
                "7" => tr!("水平镜像并顺时针 90° (7)", "Mirror H + 90° CW (7)"),
                "8" => tr!("顺时针 270° (8)", "Rotate 270° CW (8)"),
                _ => return (raw.to_owned(), None),
            };
            (name.to_owned(), None)
        }
        "tiff:ResolutionUnit" => {
            let name = match raw {
                "2" => "DPI (inches, 2)",
                "3" => "px/cm (3)",
                _ => return (raw.to_owned(), None),
            };
            (name.to_owned(), None)
        }
        "tiff:XResolution" | "tiff:YResolution" => {
            if let Some(v) = parse_rational(raw) {
                let text = if (v.fract()).abs() < 1e-6 { format!("{v:.0}") } else { format!("{v:.2}") };
                return (text, (raw.contains('/')).then(|| raw.to_owned()));
            }
            (raw.to_owned(), None)
        }
        "xmp:CreateDate" | "xmp:ModifyDate" | "xmp:MetadataDate" | "photoshop:DateCreated" | "exif:DateTimeOriginal" => (format_iso_time(raw), None),
        _ => (raw.to_owned(), None),
    }
}

fn format_iso_time(raw: &str) -> String {
    // `2024-03-12T07:48:23+09:00` → `2024-03-12 07:48:23 +09:00`
    let Some((date, rest)) = raw.split_once('T') else { return raw.to_owned() };
    if date.len() == 10 && date.as_bytes().get(4) == Some(&b'-') && date.as_bytes().get(7) == Some(&b'-') {
        if let Some(tz_at) = rest.rfind(['+', '-']).filter(|&i| i >= 8) {
            return format!("{date} {} {}", &rest[..tz_at], &rest[tz_at..]);
        }
        if let Some(hms) = rest.strip_suffix('Z') {
            return format!("{date} {hms} UTC");
        }
        return format!("{date} {rest}");
    }
    raw.to_owned()
}

fn parse_rational(s: &str) -> Option<f64> {
    if let Some((a, b)) = s.split_once('/') {
        let num: f64 = a.trim().parse().ok()?;
        let den: f64 = b.trim().parse().ok()?;
        (den > 0.0).then_some(num / den)
    } else {
        s.trim().parse().ok()
    }
}

fn record_tiff_dpi(qname: &str, val: &str, tx: &mut Option<f64>, ty: &mut Option<f64>, tu: &mut Option<u32>) {
    match qname {
        "tiff:XResolution" => *tx = parse_rational(val),
        "tiff:YResolution" => *ty = parse_rational(val),
        "tiff:ResolutionUnit" => *tu = val.trim().parse().ok(),
        _ => {}
    }
}

fn rdf_container_child(el: &XmlNode) -> Option<&XmlNode> {
    el.children.iter().find(|c| matches!(local_name(&c.name), "Seq" | "Bag" | "Alt"))
}

fn is_xml_plumbing_attr(k: &str) -> bool {
    k == "xmlns" || k.starts_with("xmlns:") || k.eq_ignore_ascii_case("rdf:about") || k.eq_ignore_ascii_case("rdf:parseType")
}

fn local_name(qname: &str) -> &str {
    qname.rsplit_once(':').map_or(qname, |(_, local)| local)
}

pub(crate) fn collapse_line(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    let mut count = 0usize;
    for ch in s.trim().chars() {
        let c = if ch == '\r' || ch == '\n' || ch == '\t' { ' ' } else { ch };
        if c == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if count >= max_chars {
            out.push('…');
            break;
        }
        out.push(c);
        count += 1;
    }
    out
}

// ============================================================================
// 零依赖轻量只读 XML 解析器（处理 PI / 注释 / CDATA / 实体 / 自闭合标签）
// ============================================================================

#[derive(Debug, Default)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    text: String,
}

fn parse_xml(input: &str) -> Vec<XmlNode> {
    let mut p = Parser { bytes: input.as_bytes(), pos: 0, node_count: 0 };
    p.parse_children(None, 0)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    node_count: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a [u8] {
        self.bytes.get(self.pos..).unwrap_or_default()
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_children(&mut self, closing: Option<&str>, depth: usize) -> Vec<XmlNode> {
        let mut nodes = Vec::new();
        while self.pos < self.bytes.len() && self.node_count < MAX_NODES {
            let Some(lt) = find_byte(self.rest(), b'<') else {
                self.pos = self.bytes.len();
                break;
            };
            self.pos += lt;
            let rest = self.rest();
            if rest.starts_with(b"<!--") {
                if let Some(end) = find_bytes(&rest[4..], b"-->") {
                    self.pos += 4 + end + 3;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"<?") {
                if let Some(end) = find_bytes(&rest[2..], b"?>") {
                    self.pos += 2 + end + 2;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"<![CDATA[") {
                if let Some(end) = find_bytes(&rest[9..], b"]]>") {
                    self.pos += 9 + end + 3;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"<!") {
                if let Some(end) = find_byte(&rest[2..], b'>') {
                    self.pos += 2 + end + 1;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"</") {
                self.pos += 2;
                let end_name = self.read_name();
                if let Some(gt) = find_byte(self.rest(), b'>') {
                    self.pos += gt + 1;
                }
                if closing.is_some_and(|c| c == end_name) {
                    break;
                }
            } else if let Some(node) = self.parse_element(depth) {
                nodes.push(node);
            }
        }
        nodes
    }

    fn parse_element(&mut self, depth: usize) -> Option<XmlNode> {
        if self.bytes.get(self.pos) != Some(&b'<') || depth >= MAX_DEPTH || self.node_count >= MAX_NODES {
            self.pos = self.pos.saturating_add(1);
            return None;
        }
        self.pos += 1;
        let name = self.read_name();
        if name.is_empty() {
            return None;
        }
        self.node_count += 1;
        let mut attrs = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            match self.bytes.get(self.pos) {
                None => break,
                Some(b'>') => {
                    self.pos += 1;
                    break;
                }
                Some(b'/') if self.bytes.get(self.pos + 1) == Some(&b'>') => {
                    self.pos += 2;
                    self_closing = true;
                    break;
                }
                _ => {
                    let ak = self.read_name();
                    if ak.is_empty() {
                        self.pos += 1;
                        continue;
                    }
                    self.skip_ws();
                    if self.bytes.get(self.pos) == Some(&b'=') {
                        self.pos += 1;
                        self.skip_ws();
                        let av = self.read_attr_value();
                        attrs.push((ak, av));
                    }
                }
            }
        }
        let mut node = XmlNode { name, attrs, children: Vec::new(), text: String::new() };
        if self_closing {
            return Some(node);
        }
        let mut text_buf = String::new();
        while self.pos < self.bytes.len() && self.node_count < MAX_NODES {
            let Some(lt) = find_byte(self.rest(), b'<') else {
                text_buf.push_str(&unescape_xml(&String::from_utf8_lossy(self.rest())));
                self.pos = self.bytes.len();
                break;
            };
            if lt > 0 {
                let raw = String::from_utf8_lossy(&self.bytes[self.pos..self.pos + lt]);
                text_buf.push_str(&unescape_xml(&raw));
                self.pos += lt;
            }
            let rest = self.rest();
            if rest.starts_with(b"</") {
                self.pos += 2;
                let end_name = self.read_name();
                if let Some(gt) = find_byte(self.rest(), b'>') {
                    self.pos += gt + 1;
                }
                if end_name == node.name {
                    break;
                }
            } else if rest.starts_with(b"<![CDATA[") {
                if let Some(end) = find_bytes(&rest[9..], b"]]>") {
                    text_buf.push_str(&String::from_utf8_lossy(&rest[9..9 + end]));
                    self.pos += 9 + end + 3;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"<!--") {
                if let Some(end) = find_bytes(&rest[4..], b"-->") {
                    self.pos += 4 + end + 3;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"<?") {
                if let Some(end) = find_bytes(&rest[2..], b"?>") {
                    self.pos += 2 + end + 2;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if rest.starts_with(b"<!") {
                if let Some(end) = find_byte(&rest[2..], b'>') {
                    self.pos += 2 + end + 1;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if let Some(child) = self.parse_element(depth + 1) {
                node.children.push(child);
            }
        }
        node.text = text_buf;
        Some(node)
    }

    fn read_name(&mut self) -> String {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.') {
                self.pos += 1;
            } else {
                break;
            }
        }
        String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned()
    }

    fn read_attr_value(&mut self) -> String {
        let Some(&quote) = self.bytes.get(self.pos) else { return String::new() };
        if quote != b'"' && quote != b'\'' {
            return String::new();
        }
        self.pos += 1;
        let start = self.pos;
        if let Some(end) = find_byte(self.rest(), quote) {
            let raw = String::from_utf8_lossy(&self.bytes[start..start + end]);
            self.pos = start + end + 1;
            unescape_xml(&raw)
        } else {
            self.pos = self.bytes.len();
            String::new()
        }
    }
}

fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|&b| b == needle)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut off = 0;
    while let Some(rel) = find_byte(&haystack[off..], first) {
        let at = off + rel;
        if haystack.get(at..at + needle.len()) == Some(needle) {
            return Some(at);
        }
        off = at + 1;
    }
    None
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            _ if ent.starts_with('#') => {
                if let Some(ch) = ent[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(ent);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_photoshop_xmp_without_raw_xml_or_data_loss() {
        let sample = r#"<?xpacket begin="﻿" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 9.1-c002 79.a6a6396, 2024/03/12-07:48:23        ">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"
    xmlns:xmpMM="http://ns.adobe.com/xap/1.6/mm/"
    xmlns:stEvt="http://ns.adobe.com/xap/1.0/sType/ResourceEvent#"
    xmlns:stRef="http://ns.adobe.com/xap/1.0/sType/ResourceRef#"
    xmlns:tiff="http://ns.adobe.com/tiff/1.0/"
    xmp:CreatorTool="Adobe Photoshop 25.5 (Windows)"
    xmp:CreateDate="2024-06-15T12:34:56+09:00"
    dc:format="image/png"
    photoshop:ColorMode="3"
    photoshop:ICCProfile="sRGB IEC61966-2.1"
    tiff:XResolution="720000/10000"
    tiff:YResolution="720000/10000"
    tiff:ResolutionUnit="2"
    xmpMM:DocumentID="adobe:docid:photoshop:abc-123">
   <xmpMM:DerivedFrom stRef:instanceID="xmp.iid:111" stRef:documentID="xmp.did:222"/>
   <xmpMM:History>
    <rdf:Seq>
     <rdf:li stEvt:action="created" stEvt:instanceID="xmp.iid:001" stEvt:when="2024-06-15T12:34:56+09:00" stEvt:softwareAgent="Adobe Photoshop 25.5"/>
     <rdf:li stEvt:action="saved" stEvt:instanceID="xmp.iid:002" stEvt:when="2024-06-15T12:40:00+09:00" stEvt:softwareAgent="Adobe Photoshop 25.5" stEvt:changed="/"/>
    </rdf:Seq>
   </xmpMM:History>
   <photoshop:TextLayers>
    <rdf:Bag>
     <rdf:li photoshop:LayerName="标题" photoshop:LayerText="序章 &amp; 开场"/>
    </rdf:Bag>
   </photoshop:TextLayers>
   <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Hall &lt;Main&gt;</rdf:li></rdf:Alt></dc:title>
   <custom:ArtistNote>保留自定义字段</custom:ArtistNote>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

        assert!(looks_like_xmp(sample));
        let mut sec = MetaSection::new("xmp", "XMP");
        let mut rep = InspectReport::default();
        assert!(parse_xmp_into(sample, &mut sec, &mut rep));
        assert_eq!(rep.dpi, Some((72.0, 72.0)));
        assert!(sec.rows.iter().all(|r| !r.value.contains("<?xpacket") && !r.value.contains("xmlns:")));
        assert!(sec.rows.iter().any(|r| r.value == "Adobe XMP Core 9.1-c002 79.a6a6396, 2024/03/12-07:48:23"));
        assert!(sec.rows.iter().any(|r| r.value == "Adobe Photoshop 25.5 (Windows)"));
        assert!(sec.rows.iter().any(|r| r.value == "2024-06-15 12:34:56 +09:00"));
        assert!(sec.rows.iter().any(|r| r.value == "RGB (3)"));
        assert!(sec.rows.iter().any(|r| r.value == "sRGB IEC61966-2.1"));
        assert!(sec.rows.iter().any(|r| r.value == "xmp.did:222" && r.detail.as_deref().is_some_and(|d| d.contains("xmp.iid:111"))));
        assert!(sec.rows.iter().any(|r| r.value.contains("created · 2024-06-15 12:34:56 +09:00 · Adobe Photoshop 25.5")));
        assert!(sec.rows.iter().any(|r| r.value.contains("saved · 2024-06-15 12:40:00 +09:00")));
        assert!(sec.rows.iter().any(|r| r.value == "标题: 序章 & 开场"));
        assert!(sec.rows.iter().any(|r| r.value == "Hall <Main>"));
        assert!(sec.rows.iter().any(|r| r.key == "custom:ArtistNote" && r.value == "保留自定义字段"));
    }
}
