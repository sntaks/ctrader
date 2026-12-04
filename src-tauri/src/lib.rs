mod bridge;
mod commands;
mod connections;
pub mod deriv;
pub mod engine;
mod events;
mod logging;
pub mod recovery;
pub mod role;
pub mod store;

use std::sync::Arc;
use std::time::Duration;

use tauri::Manager;
use tauri_specta::{Builder, Event, collect_commands, collect_events};

use bridge::{QuitFlags, TauriSink};
use connections::Connections;
use deriv::limiter::{RateLimiter, TRADE_BUCKET_PER_MINUTE};
use deriv::{DerivConfig, RestClient};
use engine::claims::Claims;
use engine::runner::{EngineConfig, EngineHandle};
use recovery::Recovery;
use store::db::History;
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
            commands::pause,
            commands::resume,
            commands::dashboard_summary,
            commands::engine_state,
            commands::match_history,
            commands::export_csv,
            commands::active_symbols,
            commands::quit_now,
            commands::stop_and_quit,
        ])
        .events(collect_events![
            events::ConnectionChanged,
            events::EngineChanged,
            events::MatchChanged,
            events::CloseBlocked,
            events::SessionStopped,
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
        .plugin(tauri_plugin_dialog::init())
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
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let history = History::open(&data_dir.join("history.sqlite3"))
                .map_err(|e| format!("could not open the trade history database: {e}"))?;
            let closed = history.close_unfinished_sessions(recovery::now_millis())?;
            if closed > 0 {
                tracing::info!(closed, "sessions left open by the last run marked as ended");
            }

            let quit = Arc::new(QuitFlags::default());
            let sink = TauriSink {
                app: app.handle().clone(),
                history: history.clone(),
                quit: quit.clone(),
                session_id: None,
                stopped: None,
            };
            let limiter = Arc::new(RateLimiter::new(TRADE_BUCKET_PER_MINUTE));
            let claims = Claims::default();
            let engine = {
                let _runtime = tauri::async_runtime::handle().inner().enter();
                EngineHandle::spawn(
                    Box::new(sink),
                    limiter.clone(),
                    claims.clone(),
                    EngineConfig::default(),
                )
            };
            let notify_app = app.handle().clone();
            let recovery = Recovery::new(
                history.clone(),
                limiter,
                claims,
                Arc::new(move |record| {
                    let _ = events::MatchChanged(record.clone()).emit(&notify_app);
                }),
                Duration::from_secs(30),
            );

            app.manage(history);
            app.manage(quit);
            app.manage(engine.clone());
            app.manage(Connections::new(
                RestClient::new(config),
                Arc::new(KeyringStore::default()),
                engine,
                Arc::new(move |follower| recovery.on_follower_connected(follower)),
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
