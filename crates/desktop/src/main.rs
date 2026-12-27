//! War Room for macOS. See docs/desktop.md.

mod app;
mod audio;
mod compose;
#[cfg(feature = "demo")]
mod demo;
mod detail;
mod fuzzy;
mod input;
mod keys;
mod layout_probe;
mod lists;
mod look;
mod mac;
#[cfg(feature = "measure")]
mod measure;
mod onboarding;
mod operators;
mod palette;
mod portraits;
mod reader;
mod room;
mod session;
mod settings;
mod strategy;
#[cfg(all(test, feature = "demo"))]
mod tests;
mod time;
mod updates;
mod verbs;
mod wave;

use std::{fmt::Display, future::ready, process};

use gpui::AppContext as _;
use session::Session;
use war_client::ConfigStore;

fn main() {
    #[cfg(feature = "measure")]
    measure::start();

    #[cfg(feature = "demo")]
    let scene = demo::Scene::from_args(std::env::args().skip(1)).unwrap_or_else(|why| fail(2, why));
    #[cfg(feature = "preview")]
    let scene = Some(scene.unwrap_or(demo::Scene::Map));
    #[cfg(feature = "demo")]
    let demo = scene.is_some();
    #[cfg(not(feature = "demo"))]
    let demo = false;
    let store = (!demo).then(|| ConfigStore::open().unwrap_or_else(|why| fail(1, why)));

    // Sockets, timers of the protocol, and signing. It has to live as long as the app.
    let network = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("network")
        .enable_all()
        .build();
    let network = network.unwrap_or_else(|why| fail(1, why));
    let runtime = network.handle().clone();

    let platform = wave::platform(gpui_platform::current_platform(false));
    let app = gpui::Application::with_platform(platform).with_assets(war_ui::Assets);
    app.on_reopen(|cx| app::show(cx).detach());
    // Launch Services can deliver URLs before the first window or connection exists.
    let (locations, mut incoming) = tokio::sync::mpsc::channel(8);
    app.on_open_urls(move |urls| {
        let known = |url: &String| {
            war_client::Location::parse(url).is_some() || war_identity::InvitationLink::is_link(url)
        };
        if let Some(url) = urls.into_iter().find(known) {
            let _ = locations.try_send(url);
        }
    });
    app.run(move |cx| {
        #[cfg(feature = "measure")]
        measure::attach(cx);
        war_ui::init(cx);
        input::init(cx);
        keys::init(cx);
        keys::set_menus(cx);
        mac::set_dock_icon();

        let session = cx.new(|_| Session::new(runtime, store));
        Session::share(session.clone(), cx);
        cx.on_system_wake({
            let session = session.clone();
            move |cx| session.update(cx, |session, cx| session.woke(cx))
        })
        .detach();
        cx.on_app_quit({
            let session = session.clone();
            move |cx| {
                session.update(cx, |session, _| session.flush());
                ready(())
            }
        })
        .detach();

        #[cfg(feature = "demo")]
        if let Some(scene) = scene {
            return demo::start(scene, &session, cx);
        }
        session.update(cx, |session, cx| session.start(cx));
        audio::install(session.read(cx).prefs.audio.clone(), cx);
        updates::start(&session, cx);
        app::watch_menu_bar(&session, cx);
        let opening = app::show(cx);
        cx.spawn(async move |cx| {
            // A cold launch from a URL should reuse the initial window, even while it opens.
            opening.await;
            while let Some(url) = incoming.recv().await {
                cx.update(app::show).await;
                cx.update(|cx| {
                    session.update(cx, |session, cx| match war_client::Location::parse(&url) {
                        Some(link) => session.open_location(link, cx),
                        None => session.open_invitation(url, cx),
                    })
                });
            }
        })
        .detach();
    });
}

fn fail(code: i32, why: impl Display) -> ! {
    eprintln!("war-desktop: {why}");
    process::exit(code)
}
