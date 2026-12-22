//! BIZ UDPGothic 本体で ClearType 向けの `symmetric_rendering` を切り、小サイズ（10〜12 px、100%）の「8」などが欠けないことを確かめる。

use crate::common;
use egui::epaint::text::{HintingTarget, SmoothHinting};
use egui::{vec2, Color32, FontFamily, FontId, Pos2, Rect};
use pigmentra_app::ui::{fonts, theme};
use skrifa::{FontRef, MetadataProvider};

const BG: u8 = 0x18;
const INK_THRESHOLD: u8 = 40;

struct GlyphApp {
    family: FontFamily,
    size: f32,
}

impl eframe::App for GlyphApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.painter().rect_filled(
            Rect::from_min_size(Pos2::ZERO, vec2(40.0, 28.0)),
            0.0,
            Color32::from_rgb(BG, BG, 0x1A),
        );
        ui.painter().text(
            egui::pos2(8.0, 14.0),
            egui::Align2::LEFT_CENTER,
            "8",
            FontId::new(self.size, self.family.clone()),
            Color32::from_rgb(0xD9, 0xD9, 0xDC),
        );
    }
}

fn check_eight_glyph(family: FontFamily, size: f32, label: &str) {
    let defs = fonts::definitions();
    let mut h = common::gpu_thread::builder()
        .with_size(vec2(40.0, 28.0))
        .with_pixels_per_point(1.0)
        .renderer(common::shared_gpu::renderer())
        .build_eframe(move |cc| {
            cc.egui_ctx.set_fonts(defs);
            GlyphApp { family, size }
        });
    h.run();
    let img = h.render().unwrap();

    let row_peaks: Vec<u8> = (0..img.height())
        .map(|y| {
            (0..img.width())
                .map(|x| img.get_pixel(x, y)[0])
                .max()
                .unwrap()
        })
        .collect();
    let first = row_peaks
        .iter()
        .position(|&p| p > INK_THRESHOLD)
        .unwrap_or_else(|| panic!("{label}: glyph '8' rendered blank"));
    let last = row_peaks.iter().rposition(|&p| p > INK_THRESHOLD).unwrap();
    let height = last - first + 1;
    let min_height = if size >= 12.0 { 8 } else { 6 };
    assert!(
        height >= min_height,
        "{label}: expected height >= {min_height}, got {height}"
    );

    // 途中の欠落（暗い行）を許さないよう、上端〜下端の全行をフィルタせず検査する。
    for (y, &peak) in row_peaks.iter().enumerate().take(last + 1).skip(first) {
        assert!(
            peak >= 110,
            "{label}: row {y} (span {first}..={last}) is broken/dim (peak {peak}): {:?}",
            &row_peaks[first..=last]
        );
    }

    // 水平の左右両側（左の線・右の線）が揃って描かれていることも確かめる。
    let (mut x_min, mut x_max) = (img.width(), 0u32);
    for y in first as u32..=last as u32 {
        for x in 0..img.width() {
            if img.get_pixel(x, y)[0] > INK_THRESHOLD {
                x_min = x_min.min(x);
                x_max = x_max.max(x);
            }
        }
    }
    let width = x_max - x_min + 1;
    let mid = x_min + width / 2;
    for y in (first as u32 + 1)..last as u32 {
        let left_peak = (x_min..mid)
            .map(|x| img.get_pixel(x, y)[0])
            .max()
            .unwrap_or(0);
        let right_peak = (mid..=x_max)
            .map(|x| img.get_pixel(x, y)[0])
            .max()
            .unwrap_or(0);
        assert!(
            left_peak >= 85 && right_peak >= 85,
            "{label}: row {y} (x={x_min}..={x_max}, mid={mid}) is missing left or right stroke (left={left_peak}, right={right_peak})"
        );
    }
}

#[test]
fn bundled_ui_fonts_cover_bopomofo_and_tone_marks() {
    // BIZ UDPGothic と同梱の補いフォントの並びで、注音符号（ㄅ〜ㄩ・原本にある拡張 U+31A0〜U+31BB）と声調記号を描ける。
    // 固定した Noto Sans TC の原本には U+31BC〜U+31BF が無いので、補いの対象は U+31BB まで。
    for (name, biz_bytes, tc_bytes) in [
        (
            "Regular",
            &include_bytes!("../../assets/fonts/BIZUDPGothic-Regular.ttf")[..],
            &include_bytes!("../../assets/fonts/PigmentraUITC-Regular.ttf")[..],
        ),
        (
            "Bold",
            &include_bytes!("../../assets/fonts/BIZUDPGothic-Bold.ttf")[..],
            &include_bytes!("../../assets/fonts/PigmentraUITC-Bold.ttf")[..],
        ),
    ] {
        let biz = FontRef::new(biz_bytes).expect("bundled BIZ font readable");
        let tc = FontRef::new(tc_bytes).expect("bundled TC font readable");
        let (biz_map, tc_map) = (biz.charmap(), tc.charmap());
        for cp in (0x3105u32..=0x312F)
            .chain(0x31A0..=0x31BB)
            .chain([0x02C7, 0x02C9, 0x02CA, 0x02CB, 0x02D9, 0x02EA, 0x02EB])
        {
            let ch = char::from_u32(cp).expect("valid scalar");
            assert!(
                biz_map.map(ch).is_some() || tc_map.map(ch).is_some(),
                "{name}: UI font fallback stack is missing U+{cp:04X} {ch}"
            );
        }
    }
}

#[test]
fn biz_fonts_disable_symmetric_rendering_and_keep_eight_intact() {
    let defs = fonts::definitions();
    for name in [fonts::REGULAR_NAME, fonts::BOLD_NAME] {
        let data = defs.font_data.get(name).expect("bundled font exists");
        assert_eq!(
            data.tweak.hinting_target,
            HintingTarget::Smooth(SmoothHinting {
                light: false,
                symmetric_rendering: false,
                preserve_linear_metrics: true,
            }),
            "{name} should disable symmetric_rendering while keeping other SmoothHinting defaults"
        );
    }

    check_eight_glyph(FontFamily::Proportional, 12.0, "regular-12");
    check_eight_glyph(FontFamily::Proportional, 10.0, "regular-10");
    check_eight_glyph(FontFamily::Name(theme::BOLD.into()), 12.0, "bold-12");
}
