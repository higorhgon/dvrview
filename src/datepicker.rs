//! Seletor de data em português: botão "dd/mm/aaaa" que abre um calendário mensal.

use chrono::{Datelike, Duration, Local, NaiveDate};
use eframe::egui::{self, Align, Layout, RichText, Stroke};

const MESES: [&str; 12] = [
    "Janeiro", "Fevereiro", "Março", "Abril", "Maio", "Junho",
    "Julho", "Agosto", "Setembro", "Outubro", "Novembro", "Dezembro",
];
const DIAS: [&str; 7] = ["Dom", "Seg", "Ter", "Qua", "Qui", "Sex", "Sáb"];

/// Mostra o botão e o calendário. Devolve `true` se o usuário escolheu outra data.
/// Datas futuras ficam desabilitadas (não existem gravações nelas).
pub fn date_picker(ui: &mut egui::Ui, id_salt: &str, date: &mut NaiveDate) -> bool {
    let view_id = egui::Id::unique((id_salt, "mes_visivel"));
    let button = ui.button(date.format("%d/%m/%Y").to_string()).on_hover_text("Escolher data");
    if button.clicked() {
        // Ao abrir, o calendário mostra o mês da data escolhida.
        ui.data_mut(|d| d.insert_temp(view_id, first_of_month(*date)));
    }

    let mut changed = false;
    egui::Popup::from_toggle_button_response(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let today = Local::now().date_naive();
            let mut month = ui.data(|d| d.get_temp(view_id)).unwrap_or_else(|| first_of_month(*date));

            // Largura fixa = 7 colunas da grade; sem isso a linha do mês ocupa toda a tela.
            let cell = egui::vec2(34.0, 26.0);
            let gap = 2.0;
            ui.set_width(cell.x * 7.0 + gap * 6.0);

            ui.horizontal(|ui| {
                if ui.small_button("«").on_hover_text("Ano anterior").clicked() {
                    month = add_months(month, -12);
                }
                if ui.small_button("‹").on_hover_text("Mês anterior").clicked() {
                    month = add_months(month, -1);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let next_month = add_months(month, 1);
                    if ui.add_enabled(add_months(month, 12) <= today, egui::Button::new("»").small()).on_hover_text("Próximo ano").clicked() {
                        month = add_months(month, 12);
                    }
                    if ui.add_enabled(next_month <= today, egui::Button::new("›").small()).on_hover_text("Próximo mês").clicked() {
                        month = next_month;
                    }
                    ui.with_layout(Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
                        ui.strong(format!("{} {}", MESES[month.month0() as usize], month.year()));
                    });
                });
            });
            ui.add_space(4.0);

            egui::Grid::new(view_id.with("grade")).spacing([gap, gap]).show(ui, |ui| {
                for d in DIAS {
                    ui.add_sized(cell, egui::Label::new(RichText::new(d).small().weak()));
                }
                ui.end_row();

                // Semana começa no domingo; preenche os dias anteriores ao dia 1 com vazio.
                let offset = month.weekday().num_days_from_sunday() as i64;
                let mut day = month - Duration::days(offset);
                loop {
                    for _ in 0..7 {
                        if day.month() == month.month() {
                            let mut text = RichText::new(day.day().to_string());
                            if day == today {
                                text = text.strong();
                            }
                            let btn = egui::Button::selectable(day == *date, text)
                                .min_size(cell)
                                .stroke(if day == today { Stroke::new(1.0, ui.visuals().selection.stroke.color) } else { Stroke::NONE });
                            if ui.add_enabled(day <= today, btn).clicked() {
                                changed = day != *date;
                                *date = day;
                                ui.close();
                            }
                        } else {
                            ui.add_sized(cell, egui::Label::new(""));
                        }
                        day += Duration::days(1);
                    }
                    ui.end_row();
                    if day.month() != month.month() {
                        break;
                    }
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Hoje").clicked() {
                    changed = today != *date;
                    *date = today;
                    ui.close();
                }
                if ui.button("Ontem").clicked() {
                    let y = today - Duration::days(1);
                    changed = y != *date;
                    *date = y;
                    ui.close();
                }
            });

            ui.data_mut(|d| d.insert_temp(view_id, month));
        });
    changed
}

fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap()
}

fn add_months(first: NaiveDate, n: i32) -> NaiveDate {
    let total = first.year() * 12 + first.month0() as i32 + n;
    NaiveDate::from_ymd_opt(total.div_euclid(12), total.rem_euclid(12) as u32 + 1, 1).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soma_meses_atravessando_o_ano() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(add_months(d, 1), NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert_eq!(add_months(d, -12), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
        assert_eq!(add_months(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), -1), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
    }
}
