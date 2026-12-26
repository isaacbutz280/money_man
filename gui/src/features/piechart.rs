use eframe::egui::{Response, Ui, Vec2b, Widget};
use egui_plot;

pub struct PieChart<'a> {
    wedges: Vec<egui_plot::Polygon<'a>>,
}

impl Widget for PieChart<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let plot = egui_plot::Plot::new("items_demo")
            .legend(egui_plot::Legend::default().position(egui_plot::Corner::LeftTop))
            .allow_boxed_zoom(false)
            .allow_scroll(false)
            .allow_double_click_reset(false)
            .allow_zoom(false)
            .allow_drag(false)
            .show_background(false)
            .show_axes([false, false])
            .show_x(false)
            .show_y(false)
            .center_x_axis(true)
            .center_y_axis(true)
            .data_aspect(1.0)
            // egui_plot 0.28.1 does not re-export Vec2b at its crate root;
            // use the eframe::egui re-export instead.
            .auto_bounds(Vec2b::TRUE);

        plot.show(ui, |plot_ui| {
            for pg in self.wedges {
                plot_ui.polygon(pg)
            }
        })
        .response
    }
}

/// Pure geometry for the pie chart: the `(start, end)` angle pair (radians)
/// for each data entry, or `None` when the chart would be meaningless (no
/// entries, or a non-positive/NaN total). The old code divided by the total
/// unconditionally, which produced NaN wedges for empty or all-zero data;
/// this keeps that check pure and unit-testable.
pub fn wedge_angles(data: &[(&str, f64)]) -> Option<Vec<(f64, f64)>> {
    let sum: f64 = data.iter().map(|d| d.1).sum();
    // Reject zero, negative, and NaN totals.
    if data.is_empty() || sum <= 0.0 || sum.is_nan() {
        return None;
    }
    let mut angles = Vec::with_capacity(data.len());
    let mut end_angle = 0.0;
    for d in data {
        let start_angle = end_angle;
        end_angle = start_angle + (d.1 / sum) * 2.0 * std::f64::consts::PI;
        angles.push((start_angle, end_angle));
    }
    Some(angles)
}

impl PieChart<'_> {
    pub fn new(data: &[(&str, f64)]) -> Self {
        let fidelity = 100;

        // Empty or non-positive data renders no wedges (see `wedge_angles`).
        let angles = wedge_angles(data).unwrap_or_default();

        let mut wedges = vec![];

        for (d, &(start_angle, end_angle)) in data.iter().zip(angles.iter()) {
            let l1 = egui_plot::PlotPoints::from_parametric_callback(
                |t| (start_angle.cos() * t, start_angle.sin() * t),
                1.0..=0.0,
                fidelity,
            );

            let l2 = egui_plot::PlotPoints::from_parametric_callback(
                |t| (end_angle.cos() * t, end_angle.sin() * t),
                0.0..=1.0,
                1000,
            );

            let l3 = egui_plot::PlotPoints::from_parametric_callback(
                |t| (t.cos(), t.sin()),
                end_angle..=start_angle,
                1000,
            );

            let mut pp_vec = vec![];
            pp_vec.append(&mut l2.points().to_vec());
            pp_vec.append(&mut l3.points().to_vec());
            pp_vec.append(&mut l1.points().to_vec());

            let pp_vec = pp_vec
                .iter_mut()
                .map(|pp| egui_plot::PlotPoint::new(round(pp.x, 7), round(pp.y, 7)))
                .collect();

            // egui_plot 0.39 reordered `Polygon::new` to `(name, series)`.
            wedges.push(egui_plot::Polygon::new(
                d.0.to_string(),
                egui_plot::PlotPoints::Owned(pp_vec),
            ));
        }

        Self { wedges }
    }
}

pub fn round(num: f64, decimals: u32) -> f64 {
    let precison = 10i32.pow(decimals) as f64;
    (num * precison).round() / precison
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    #[test]
    fn empty_data_has_no_wedges() {
        assert!(wedge_angles(&[]).is_none());
    }

    #[test]
    fn all_zero_totals_have_no_wedges() {
        // The old code divided by zero here and produced NaN wedges.
        assert!(wedge_angles(&[("a", 0.0), ("b", 0.0)]).is_none());
    }

    #[test]
    fn non_positive_or_nan_totals_have_no_wedges() {
        assert!(wedge_angles(&[("a", -5.0)]).is_none());
        assert!(wedge_angles(&[("a", f64::NAN)]).is_none());
    }

    #[test]
    fn normal_data_spans_the_full_circle() {
        let angles = wedge_angles(&[("a", 1.0), ("b", 3.0)]).expect("angles");
        assert_eq!(angles.len(), 2);
        let two_pi = 2.0 * std::f64::consts::PI;
        // First wedge: 0 .. pi/2 (1/4 of the circle).
        assert!((angles[0].0 - 0.0).abs() < EPS);
        assert!((angles[0].1 - two_pi / 4.0).abs() < EPS);
        // Second wedge: pi/2 .. 2*pi (3/4 of the circle).
        assert!((angles[1].0 - two_pi / 4.0).abs() < EPS);
        assert!((angles[1].1 - two_pi).abs() < EPS);
    }

    #[test]
    fn wedges_are_contiguous() {
        let angles = wedge_angles(&[("a", 2.0), ("b", 1.0), ("c", 1.0)]).expect("angles");
        for pair in angles.windows(2) {
            assert!((pair[0].1 - pair[1].0).abs() < EPS, "wedges must touch");
        }
    }

    #[test]
    fn chart_with_no_wedges_renders_nothing() {
        // PieChart::new must not panic on degenerate data.
        let chart = PieChart::new(&[]);
        assert!(chart.wedges.is_empty());
        let chart = PieChart::new(&[("a", 0.0)]);
        assert!(chart.wedges.is_empty());
    }
}
