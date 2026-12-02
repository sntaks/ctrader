mod bridge;
mod commands;
mod connections;
pub mod deriv;
pub mod engine;
mod events;
mod logging;
pub mod role;
pub mod store;

use std::sync::Arc;

use tauri::Manager;
use tauri_specta::{Builder, Event, collect_commands, collect_events};

use bridge::{MatchHistory, QuitFlags, TauriSink};
use connections::Connections;
use deriv::limiter::{RateLimiter, TRADE_BUCKET_PER_MINUTE};
use deriv::{DerivConfig, RestClient};
use engine::runner::{EngineConfig, EngineHandle};
use store::secrets::KeyringStore;

pub fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            commands::app_info,
            commands::connections,
            commands::save_token,
            commands::clear_token,
            commands::list_accounts,
            commands::select_account,
            commands::load_settings,
            commands::start_session,
            commands::stop_session,
            commands::engine_state,
            commands::match_history,
            commands::active_symbols,
            commands::quit_now,
            commands::stop_and_quit,
        ])
        .events(collect_events![
            events::ConnectionChanged,
            events::EngineChanged,
            events::MatchChanged,
            events::CloseBlocked,
        ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    deriv::install_crypto_provider();

    let builder = specta_builder();

    #[cfg(debug_assertions)]
    builder
        .export(
            specta_typescript::Typescript::default(),
            "../src/lib/bindings.ts",
        )
        .expect("failed to export TypeScript bindings");

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .invoke_handler(builder.invoke_handler())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let running = window.state::<EngineHandle>().is_running();
                let allowed = window
                    .state::<Arc<QuitFlags>>()
                    .allow_close
                    .load(std::sync::atomic::Ordering::SeqCst);
                if running && !allowed {
                    api.prevent_close();
                    let _ = events::CloseBlocked.emit(window.app_handle());
                }
            }
        })
        .setup(move |app| {
            let log_dir = app.path().app_log_dir()?;
            app.manage(logging::init(&log_dir)?);
            builder.mount_events(app);

            let config = DerivConfig::production();
            if config.app_id.is_none() {
                tracing::error!("built without DERIV_APP_ID; Deriv will reject every request");
            }
            let history = MatchHistory::default();
            let quit = Arc::new(QuitFlags::default());
            let sink = TauriSink {
                app: app.handle().clone(),
                history: history.clone(),
                quit: quit.clone(),
            };
            let limiter = Arc::new(RateLimiter::new(TRADE_BUCKET_PER_MINUTE));
            let engine = {
                let _runtime = tauri::async_runtime::handle().inner().enter();
                EngineHandle::spawn(Box::new(sink), limiter, EngineConfig::default())
            };

            app.manage(history);
            app.manage(quit);
            app.manage(engine.clone());
            app.manage(Connections::new(
                RestClient::new(config),
                Arc::new(KeyringStore::default()),
                engine,
            ));

            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                handle.state::<Connections>().restore(&handle).await;
            });

            tracing::info!(version = env!("CARGO_PKG_VERSION"), "app started");
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    #[test]
    fn export_bindings() {
        super::specta_builder()
            .export(
                specta_typescript::Typescript::default(),
                "../src/lib/bindings.ts",
            )
            .expect("failed to export TypeScript bindings");
    }
}
