use std::env;
use std::fs::{self, File};
use std::path::PathBuf;

use ico::{IconDir, IconDirEntry, IconImage, ResourceType};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};

fn render_svg(tree: &Tree, size: u32) -> Vec<u8> {
    let mut pixmap = Pixmap::new(size, size).expect("failed to create pixmap");
    let svg_size = tree.size();
    let scale_x = size as f32 / svg_size.width();
    let scale_y = size as f32 / svg_size.height();
    let transform = Transform::from_scale(scale_x, scale_y);
    resvg::render(tree, transform, &mut pixmap.as_mut());

    // tiny-skia produces premultiplied RGBA; un-premultiply into straight RGBA for ICO / tray HICON.
    let mut rgba = pixmap.take();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = a as f32 / 255.0;
            px[0] = ((px[0] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            px[1] = ((px[1] as f32 / af).round()).clamp(0.0, 255.0) as u8;
            px[2] = ((px[2] as f32 / af).round()).clamp(0.0, 255.0) as u8;
        }
    }
    rgba
}

fn downscale_2x_box(src: &[u8], src_size: u32) -> Vec<u8> {
    let dst_size = src_size / 2;
    let mut dst = vec![0u8; (dst_size * dst_size * 4) as usize];
    for y in 0..dst_size {
        for x in 0..dst_size {
            let mut r = 0u32;
            let mut g = 0u32;
            let mut b = 0u32;
            let mut a = 0u32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let idx = (((y * 2 + dy) * src_size + (x * 2 + dx)) * 4) as usize;
                    let alpha = src[idx + 3] as u32;
                    r += src[idx] as u32 * alpha;
                    g += src[idx + 1] as u32 * alpha;
                    b += src[idx + 2] as u32 * alpha;
                    a += alpha;
                }
            }
            let out_idx = ((y * dst_size + x) * 4) as usize;
            let avg_a = (a / 4) as u8;
            dst[out_idx + 3] = avg_a;
            if a > 0 {
                dst[out_idx] = ((r + a / 2) / a).min(255) as u8;
                dst[out_idx + 1] = ((g + a / 2) / a).min(255) as u8;
                dst[out_idx + 2] = ((b + a / 2) / a).min(255) as u8;
            }
        }
    }
    dst
}

fn main() {
    println!("cargo:rerun-if-changed=assets/lumen.svg");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let svg_bytes = fs::read("assets/lumen.svg").expect("failed to read assets/lumen.svg");
    let tree = Tree::from_data(&svg_bytes, &Options::default()).expect("failed to parse lumen.svg");

    // 1. Multi-resolution .ico (16, 24, 32, 48, 64, 256)
    let mut icon_dir = IconDir::new(ResourceType::Icon);
    for &size in &[16u32, 24, 32, 48, 64, 256] {
        let rgba = render_svg(&tree, size);
        let image = IconImage::from_rgba_data(size, size, rgba);
        let entry = IconDirEntry::encode(&image).expect("failed to encode icon entry");
        icon_dir.add_entry(entry);
    }

    let ico_path = out_dir.join("lumen.ico");
    let ico_file = File::create(&ico_path).expect("failed to create lumen.ico");
    icon_dir.write(ico_file).expect("failed to write lumen.ico");

    // 2. Crisp 64x64 supersampled tray icon (rendered at 128x128 then 2x box downscaled)
    let hi_res = render_svg(&tree, 128);
    let tray_64 = downscale_2x_box(&hi_res, 128);
    let tray_path = out_dir.join("tray_icon_64.rgba");
    fs::write(&tray_path, tray_64).expect("failed to write tray_icon_64.rgba");

    // 3. Embed .ico into Windows executable resources
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("non-utf8 ico path"));
    res.set("ProductName", "Lumen");
    res.set("FileDescription", "Lumen — Fast Screenshot, Pin & Beautify Utility");
    res.compile().expect("failed to compile Windows resources");
}
