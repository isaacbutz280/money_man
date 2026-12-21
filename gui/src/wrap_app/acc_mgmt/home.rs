use crate::wrap_app::Session;
use eframe::egui;
use crate::features::{piechart, welcome_msg};

#[derive(Default)]
pub struct Home;

impl super::AccDisp for Home {
    fn disp_name(&self) -> String {
        "Home".to_string()
    }
    
    fn update(
        &mut self,
        ctx: &egui::Context,
        _frame: &mut eframe::Frame,
        acc: &mut Box<app::Account>,
        _session: &mut Session,
    ) {

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.columns(2, |columns| {
                columns[0].with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.add_space(ui.available_height() / 3.0);
                    ui.add(welcome_msg::WelcomeMsg::new(
                        acc.get_name().to_string(),
                        acc.get_date().to_string(),
                    ));
                });

                let t = acc.get_portfolio().view_vopes()
                    .values()
                    .map(|d| (d.name.as_str(), d.budget.as_f64()))
                    .collect::<Vec<(&str, f64)>>();

                // No budgets (or no envelopes) means the pie chart would be
                // meaningless; say so instead of dividing by zero.
                if piechart::wedge_angles(&t).is_some() {
                    columns[1].add(piechart::PieChart::new(&t));
                } else {
                    columns[1].label("No budget set");
                }
            });
        });

    }
    
}
