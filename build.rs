use std::fs::File;
use std::path::Path;

fn svg_to_ico(svg_path: &str, ico_path: &str) {
    let svg_data = std::fs::read(svg_path).expect("failed to read SVG icon");
    let opt = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers::default();
    let tree = resvg::usvg::Tree::from_data(&svg_data, &opt, &resolvers).expect("invalid SVG");
    let mut icon_dir = ico::IconDir::new(ico::ResourceType::Icon);

    for &size in &[16u32, 24, 32, 48, 64, 128, 256] {
        let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).expect("pixmap alloc");
        let sx = size as f32 / tree.size().width();
        let sy = size as f32 / tree.size().height();
        let transform = resvg::tiny_skia::Transform::from_scale(sx, sy);
        resvg::render(&tree, transform, &mut pixmap.as_mut());

        // tiny-skia outputs premultiplied RGBA; un-premultiply for crisp ICO alpha
        let mut rgba = pixmap.take();
        for px in rgba.chunks_exact_mut(4) {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                px[0] = ((px[0] as u32 * 255) / a).min(255) as u8;
                px[1] = ((px[1] as u32 * 255) / a).min(255) as u8;
                px[2] = ((px[2] as u32 * 255) / a).min(255) as u8;
            }
        }
        let img = ico::IconImage::from_rgba_data(size, size, rgba);
        icon_dir.add_entry(ico::IconDirEntry::encode(&img).expect("encode ico entry"));
    }

    let mut out = File::create(ico_path).expect("create ico");
    icon_dir.write(&mut out).expect("write ico");
}

fn main() {
    println!("cargo:rerun-if-changed=assets/app_icon.svg");
    println!("cargo:rerun-if-changed=assets/pdf_file_icon.svg");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    if Path::new("assets/app_icon.svg").exists() {
        svg_to_ico("assets/app_icon.svg", "assets/app_icon.ico");
    }
    if Path::new("assets/pdf_file_icon.svg").exists() {
        svg_to_ico("assets/pdf_file_icon.svg", "assets/pdf_file_icon.ico");
    }

    embed_resource::compile("assets/app.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
