//! 调试：打印某页解释出的文字与字体。`cargo run -p anytools-translate --example dump -- a.pdf 1`
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let doc = lopdf::Document::load(&a[1]).expect("load");
    let page: u32 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let id = doc.get_pages()[&page];
    let pg = anytools_translate::content::extract(&doc, id);
    for (i, f) in pg.fonts.iter().enumerate() {
        println!(
            "font {i}: {} math={} composite={}",
            f.name, f.math, f.composite
        );
    }
    let mut line = String::new();
    let mut last_y = f32::NAN;
    for g in &pg.glyphs {
        let y = g.trm[5];
        if (y - last_y).abs() > g.size * 0.5 && !line.is_empty() {
            println!("{:6.1} | {line}", last_y);
            line.clear();
        }
        last_y = y;
        line.push_str(&g.text);
    }
    println!("{:6.1} | {line}", last_y);
    let bad = pg.glyphs.iter().filter(|g| g.text == "\u{fffd}").count();
    println!(
        "glyphs {} unmapped {} in_form {}",
        pg.glyphs.len(),
        bad,
        pg.glyphs.iter().filter(|g| g.in_form).count()
    );
}
