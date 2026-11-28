mod app;
mod chrome;
mod editor;
mod input;
mod project;
mod theme;

pub const EDITOR_ID: &str = "quip-editor";
pub const PALETTE_ID: &str = "quip-palette";
pub const FIND_ID: &str = "quip-find";

fn main() -> eframe::Result<()> {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([680.0, 420.0])
            .with_title("Quip")
            .with_app_id("dev.quip.editor"),
        persist_window: true,
        ..Default::default()
    };

    eframe::run_native(
        "Quip",
        options,
        Box::new(|cc| Ok(Box::new(app::QuipApp::new(cc)))),
    )
}
