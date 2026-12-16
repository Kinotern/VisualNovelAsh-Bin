use vnab_core::engine::Shelf;
/// Unknown names stay in Other; gallery classification must never discard assets.
pub(crate) fn classify(game: &str, name: &str) -> (Shelf, String) {
    let low = name.to_ascii_lowercase();
    if low.contains("_thum") || low.contains("cgthum") {
        return (Shelf::Other, "thumbnails".into());
    }
    match game {
        "Tiny Snow" => {
            if low.starts_with("scfig") || low.starts_with("spexfig") {
                return (Shelf::Sprite, low.split('_').next().unwrap_or(&low).to_owned());
            }
            if low.starts_with("cbcg") {
                let group = if low.starts_with("cbcgold") {
                    "cbcgold"
                } else if low.starts_with("cbcgsp") {
                    "cbcgsp"
                } else {
                    low.split('_').next().unwrap_or(&low)
                };
                return (Shelf::Cg, group.to_owned());
            }
            if low.starts_with("spexcg") || low.starts_with("excgfig") {
                return (Shelf::Cg, low.chars().take_while(|c| !c.is_ascii_digit()).collect());
            }
            if low.starts_with("scbackground") || low.starts_with("bgstaff") {
                return (Shelf::Other, "backgrounds".into());
            }
        }
        "Epiphyllum in Love" => {
            if low.starts_with("fig") {
                return (Shelf::Sprite, low.split('_').next().unwrap_or(&low).to_owned());
            }
            if low.starts_with("thcg") || low.starts_with("thmov") || low.starts_with("vcr") {
                return (Shelf::Cg, low.split('_').next().unwrap_or(&low).chars().take_while(|c| !c.is_ascii_digit()).collect());
            }
            if low.starts_with("thbg") {
                return (Shelf::Other, "backgrounds".into());
            }
        }
        "Dream Ending" => {
            if low.starts_with("mmfig") {
                let mut parts = low.split('_');
                let prefix = parts.next().unwrap_or("mmfig");
                let pose = parts.next().unwrap_or("");
                return (Shelf::Sprite, if pose.len() == 2 { format!("{prefix}_{pose}") } else { prefix.to_owned() });
            }
            if low.starts_with("figa") || low.starts_with("figb") || low.starts_with("figc") {
                return (Shelf::Sprite, low.split('_').next().unwrap_or(&low).to_owned());
            }
            if low.starts_with("mmcg") || low.starts_with("mmqcg") || low.starts_with("cgas") {
                return (Shelf::Cg, low.chars().take_while(|c| !c.is_ascii_digit()).collect());
            }
            if low.starts_with("mmbg") || low.starts_with("background") {
                return (Shelf::Other, "backgrounds".into());
            }
        }
        _ => {}
    }
    if low.starts_with("gf")
        || low.starts_with("rongtit")
        || low.starts_with("num")
        || low.starts_with("sys")
        || low.starts_with("dia")
        || low.starts_with("option")
        || low.starts_with("title")
    {
        return (Shelf::Other, "ui".into());
    }
    (Shelf::Other, "misc".into())
}
