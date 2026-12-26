use super::*;
use egui::{pos2, vec2, Align2, FontId, Rect, Sense};

fn single_line(ui: &egui::Ui, rect: Rect, text: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        FontId::proportional(size),
        color,
    );
    job.wrap.max_width = rect.width();
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        rect.left_center() - vec2(0., galley.size().y / 2.),
        galley,
        color,
    );
}

impl App {
    pub(super) fn home_page(&mut self, ui: &mut egui::Ui) {
        let area = ui.available_height();
        let compact = area < 450.0;
        let height = if compact {
            110.0
        } else {
            (area * 0.30).clamp(134.0, 212.0)
        };
        let row_height = if compact {
            ((area - height - 62.) / 4.).floor().clamp(38., 58.)
        } else {
            ((area - height - 82.) / 4.).floor().clamp(58., 88.)
        };
        self.window_banner(ui, height);
        let (title, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), if compact { 28.0 } else { 36.0 }),
            Sense::hover(),
        );
        ui.painter().text(
            title.left_center() + vec2(2., 0.),
            Align2::LEFT_CENTER,
            "功能概览",
            FontId::proportional(16.),
            TEXT,
        );
        let categories = [
            (
                Page::Pickup,
                "快捷拾取、长按 F 连点、一键丢弃",
                PICKUP_ENABLED | F_REPEAT_ENABLED | DISCARD_ENABLED,
            ),
            (
                Page::Battle,
                "长枪瞬切、双鞭、鞭子瞬切、卡鞭子无减速、循环切枪",
                SPEAR_ENABLED
                    | WHIP_ENABLED
                    | WHIP_SWITCH_ENABLED
                    | WHIP_NO_SLOW_ENABLED
                    | GUN_ENABLED,
            ),
            (
                Page::Flight,
                "快速飞、左右飞、转圈圈",
                QUICK_ENABLED | SIDE_ENABLED | SPIN_ENABLED,
            ),
            (Page::MultiInstance, "创建、启动和管理游戏实例", 0),
        ];
        let mask = self.enabled_mask();
        ui.spacing_mut().item_spacing.y = if compact { 6. } else { 10. };
        for (page, detail, bits) in categories {
            let (rect, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_height), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), page.title())
            });
            let hover = response.hovered() || response.has_focus();
            let p = ui.painter();
            let color = page.color();
            p.rect(
                rect,
                11.,
                if hover { CONTROL } else { SURFACE },
                Stroke::new(
                    1.0_f32,
                    if hover {
                        color.gamma_multiply(0.6)
                    } else {
                        DIVIDER
                    },
                ),
            );
            let center = rect.left_center();
            let x = rect.left() + if compact { 54. } else { 68. };
            let y = center.y;
            if compact {
                super::icon_tile(ui, center + vec2(27., 0.), page.icon(), color, 28.);
            } else {
                super::icon_tile(ui, center + vec2(34., 0.), page.icon(), color, 38.);
            }
            p.text(
                pos2(x, if compact { y } else { y - 11. }),
                Align2::LEFT_CENTER,
                page.title(),
                FontId::proportional(16.),
                TEXT,
            );
            let right = rect.right();
            if bits != 0 {
                let count = (mask & bits).count_ones();
                let status = if count == 0 {
                    "已关闭".to_owned()
                } else {
                    format!("已开启  {} / {}", count, bits.count_ones())
                };
                p.text(
                    pos2(right - 43., y),
                    Align2::RIGHT_CENTER,
                    status,
                    FontId::proportional(13.),
                    if count > 0 { ACCENT } else { MUTED },
                );
            } else {
                p.text(
                    pos2(right - 43., y),
                    Align2::RIGHT_CENTER,
                    "管理实例",
                    FontId::proportional(13.),
                    MUTED,
                );
            }
            p.text(
                pos2(right - 21., y),
                Align2::CENTER_CENTER,
                icons::CARET_RIGHT,
                icon_font(16.),
                if hover { TEXT } else { MUTED },
            );
            if !compact {
                let detail_rect = Rect::from_min_max(pos2(x, y + 1.), pos2(right - 123., y + 25.));
                single_line(ui, detail_rect, detail, 13., MUTED);
            }
            if response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.page = page;
            }
        }
    }

    pub(super) fn landscape_texture(&mut self, ui: &egui::Ui) -> &egui::TextureHandle {
        self.landscape.get_or_insert_with(|| {
            let image =
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/night-lake.png"))
                    .expect("embedded landscape");
            ui.ctx().load_texture(
                "night-lake",
                egui::ColorImage::from_rgba_unmultiplied(
                    [image.width as usize, image.height as usize],
                    &image.rgba,
                ),
                egui::TextureOptions::LINEAR,
            )
        })
    }

    fn window_banner(&mut self, ui: &mut egui::Ui, height: f32) {
        let landscape = self.landscape_texture(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let compact = rect.width() < 485.;
        let w = (4.0 * height).min(rect.width());
        let image_rect = Rect::from_min_max(pos2(rect.right() - w, rect.top()), rect.max);
        let rounding = if w < rect.width() {
            egui::Rounding {
                nw: 0.,
                sw: 0.,
                ne: 12.,
                se: 12.,
            }
        } else {
            egui::Rounding::same(12.)
        };
        let trim = (0.5 - w / (8. * height)).max(0.);
        let uv = Rect::from_min_max(pos2(trim * 1.32, 0.), pos2(1. - trim * 0.68, 1.));
        ui.painter()
            .rect_filled(rect, 12., Color32::from_rgb(17, 38, 53));
        egui::Image::new((landscape.id(), image_rect.size()))
            .rounding(rounding)
            .uv(uv)
            .paint_at(ui, image_rect);
        ui.painter().rect_stroke(
            rect,
            12.,
            Stroke::new(1.0_f32, Color32::from_rgb(47, 74, 91)),
        );
        let x = rect.left() + if compact { 17. } else { 24. };
        let y = rect.center().y;
        let offset = if height < 120. { 6. } else { 0. };
        let p = ui.painter();
        p.text(
            pos2(x, y - 39. + offset),
            Align2::LEFT_CENTER,
            icons::DESKTOP,
            icon_font(16.),
            ACCENT,
        );
        p.text(
            pos2(x + 23., y - 39. + offset),
            Align2::LEFT_CENTER,
            "目标窗口",
            FontId::proportional(13.),
            ACCENT,
        );
        let target = if self.target_path.is_empty() {
            "尚未选择窗口"
        } else if self.target_title.is_empty() {
            "已选择游戏窗口"
        } else {
            &self.target_title
        };
        let text_rect = Rect::from_min_max(
            pos2(x, y - 28.),
            pos2(rect.left() + rect.width() * 0.55, y + 12.),
        );
        single_line(ui, text_rect, target, if compact { 22. } else { 27. }, TEXT);
        ui.interact(text_rect, ui.id().with("current_target"), Sense::hover())
            .on_hover_text(target);
        let label = if self.target_path.is_empty() {
            "选择窗口"
        } else {
            "更换窗口"
        };
        let button_rect = Rect::from_min_size(pos2(x, y + 21. - offset), vec2(109., 30.));
        let response = ui.interact(button_rect, ui.id().with("change_target"), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
        });
        let hover = response.hovered() || response.has_focus();
        ui.painter().rect(
            button_rect,
            7.,
            if hover {
                Color32::from_rgb(46, 89, 98)
            } else {
                Color32::from_rgb(32, 60, 76)
            },
            Stroke::new(
                1.0_f32,
                if hover {
                    ACCENT
                } else {
                    Color32::from_rgb(62, 97, 110)
                },
            ),
        );
        ui.painter().text(
            button_rect.center() - vec2(10., 1.),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(13.5),
            TEXT,
        );
        ui.painter().text(
            button_rect.right_center() - vec2(19., 0.),
            Align2::CENTER_CENTER,
            icons::ARROW_UP_RIGHT,
            icon_font(15.),
            TEXT,
        );
        if response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.page = Page::Settings;
        }
    }
}
