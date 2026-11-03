use ariadne_core::event::{DetectedGame, Event, Snapshot};
use ariadne_core::{Command, Conduit};
use freya::prelude::*;

pub struct AriadneApp {
    conduit: Conduit,
}

impl AriadneApp {
    pub fn new(conduit: Conduit) -> Self {
        Self { conduit }
    }
}

impl App for AriadneApp {
    fn render(&self) -> impl IntoElement {
        let conduit = self.conduit.clone();
        use_provide_context(|| conduit.clone());
        use_init_theme(dark_theme);
        let mut status = use_state(|| "starting core...".to_string());
        let mut snapshot = use_state(|| None::<Snapshot>);
        use_hook(move || {
            spawn(async move {
                let Ok((snap, mut events)) = conduit.subscribe().await else {
                    status.set("core: unreachable".into());
                    return;
                };
                status.set("core: connected".into());
                snapshot.set(Some(snap));
                conduit.execute(Command::LoadGameCatalog).await.ok();
                conduit.execute(Command::DetectGames).await.ok();
                while let Ok(event) = events.recv().await {
                    if let Event::Snapshot(snap) = event {
                        snapshot.set(Some(snap));
                    }
                }
            });
        });
        let show_setup = snapshot
            .read()
            .as_ref()
            .is_some_and(|s| s.instances.names.is_empty());
        let detected = snapshot
            .read()
            .as_ref()
            .map(|s| s.instances.detected.clone())
            .unwrap_or_default();
        rect()
            .width(Size::fill())
            .height(Size::fill())
            .content(Content::flex())
            .theme_background()
            .theme_color()
            .child(Header)
            .child(ModlistPanel { snapshot })
            .child(StatusBar { status, snapshot })
            .child(
                Popup::new()
                    .width(Size::px(420.))
                    .maybe(show_setup, |popup| {
                        popup
                            .child(PopupTitle::new("set up instance".to_string()))
                            .child(InstanceSetup { detected })
                    }),
            )
    }
}

#[derive(PartialEq)]
struct Header;

impl Component for Header {
    fn render(&self) -> impl IntoElement {
        rect()
            .horizontal()
            .width(Size::fill())
            .content(Content::flex())
            .padding(Gaps::new(8., 16., 8., 16.))
            .spacing(8.)
            .child(label().text("Ariadne").font_size(18.))
            .child(rect().width(Size::flex(1.)))
            .child(Button::new().child("Profiles"))
            .child(Button::new().child("Settings"))
    }
}

#[derive(PartialEq)]
struct ModlistPanel {
    snapshot: State<Option<Snapshot>>,
}

impl Component for ModlistPanel {
    fn render(&self) -> impl IntoElement {
        let text = match self
            .snapshot
            .read()
            .as_ref()
            .and_then(|s| s.instances.active.as_ref())
        {
            Some(active) => active.clone(),
            None => "no instance loaded".to_string(),
        };
        rect()
            .width(Size::fill())
            .height(Size::flex(1.))
            .center()
            .child(text)
    }
}

#[derive(PartialEq)]
struct StatusBar {
    status: State<String>,
    snapshot: State<Option<Snapshot>>,
}

impl Component for StatusBar {
    fn render(&self) -> impl IntoElement {
        let active = self
            .snapshot
            .read()
            .as_ref()
            .and_then(|s| s.instances.active.clone())
            .unwrap_or_default();
        rect()
            .horizontal()
            .width(Size::fill())
            .content(Content::flex())
            .padding(Gaps::new(4., 16., 4., 16.))
            .child(self.status.read().as_str())
            .child(rect().width(Size::flex(1.)))
            .child(active)
    }
}

#[derive(PartialEq)]
struct InstanceSetup {
    detected: Vec<DetectedGame>,
}

impl Component for InstanceSetup {
    fn render(&self) -> impl IntoElement {
        let conduit = use_consume::<Conduit>();
        if self.detected.is_empty() {
            return PopupContent::new().child("no supported games detected");
        }
        PopupContent::new().children(self.detected.iter().map(|game| {
            let name = game.name.clone();
            let vendor = game.game.vendor;
            let conduit = conduit.clone();
            Button::new()
                .on_press(move |_| {
                    let conduit = conduit.clone();
                    let name = name.clone();
                    spawn(async move {
                        conduit
                            .execute(Command::AddInstance { name, vendor })
                            .await
                            .ok();
                    });
                })
                .child(format!("{}  ({})", game.name, game.game.path))
                .into()
        }))
    }
}
