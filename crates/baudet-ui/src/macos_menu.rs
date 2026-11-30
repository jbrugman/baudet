use baudet_i18n::{Key, Language, Texts};
use baudet_settings::config::Appearance;
use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion,
    NSAboutPanelOptionCredits, NSApplication, NSImage, NSMenu, NSMenuItem,
};
use objc2_foundation::{ns_string, MainThreadMarker, NSAttributedString, NSData, NSDictionary, NSObject, NSString};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Guide,
    Appearance(Appearance),
    ZoomIn,
    ZoomOut,
}

const ITEMS: [(Key, Action); 6] = [
    (Key::HelpGuide, Action::Guide),
    (Key::AppearanceSystem, Action::Appearance(Appearance::System)),
    (Key::AppearanceLight, Action::Appearance(Appearance::Light)),
    (Key::AppearanceDark, Action::Appearance(Appearance::Dark)),
    (Key::ZoomIn, Action::ZoomIn),
    (Key::ZoomOut, Action::ZoomOut),
];

struct MenuTargetState {
    sender: Sender<Action>,
    ctx: egui::Context,
    icon: Retained<NSImage>,
}

define_class!(
    // SAFETY: NSObject has no additional subclassing requirements.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MenuTargetState]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(baudetMenuAction:))]
        fn select(&self, item: &NSMenuItem) {
            if let Some((_, action)) = ITEMS.get(item.tag() as usize) {
                let _ = self.ivars().sender.send(*action);
                self.ivars().ctx.request_repaint();
            }
        }

        #[unsafe(method(baudetStandardAbout:))]
        fn show_about(&self, _sender: &AnyObject) {
            let name = ns_string!("Baudet");
            let version = NSString::from_str(env!("CARGO_PKG_VERSION"));
            let body = NSString::from_str(&about_credits(Texts::get(Key::AboutBody)));
            let credits = NSAttributedString::initWithString(NSAttributedString::alloc(), &body);
            // SAFETY: The keys are AppKit's standard About options, with their expected types.
            unsafe {
                let options = NSDictionary::from_slices(
                    &[NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionCredits],
                    &[name.as_ref(), version.as_ref(), self.ivars().icon.as_ref(), credits.as_ref()],
                );
                NSApplication::sharedApplication(self.mtm()).orderFrontStandardAboutPanelWithOptions(&options);
            }
        }
    }
);

pub(crate) struct NativeMenu {
    // NSMenuItem does not retain its action target.
    _target: Retained<MenuTarget>,
    actions: Receiver<Action>,
    view: (Retained<NSMenuItem>, Retained<NSMenu>),
    help: (Retained<NSMenuItem>, Retained<NSMenu>),
    about: Retained<NSMenuItem>,
    items: [Retained<NSMenuItem>; ITEMS.len()],
    language: Option<Language>,
    appearance: Option<Appearance>,
}

impl NativeMenu {
    pub(crate) fn install(ctx: &egui::Context, appearance: Appearance) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let app = NSApplication::sharedApplication(mtm);
        let bar = app.mainMenu()?;
        let app_menu = bar.itemAtIndex(0)?.submenu()?;
        let about = (0..app_menu.numberOfItems())
            .filter_map(|index| app_menu.itemAtIndex(index))
            .find(|item| item.action() == Some(sel!(orderFrontStandardAboutPanel:)))?;
        let icon = NSImage::initWithData(mtm.alloc(), &NSData::with_bytes(include_bytes!("../assets/baudet.png")))?;
        let (sender, actions) = mpsc::channel();
        let target = mtm.alloc::<MenuTarget>().set_ivars(MenuTargetState { sender, ctx: ctx.clone(), icon });
        // SAFETY: The receiver has initialized ivars, and NSObject initializes the superclass.
        let target: Retained<MenuTarget> = unsafe { msg_send![super(target), init] };
        let items = std::array::from_fn(|index| {
            let item = NSMenuItem::new(mtm);
            item.setTag(index as isize);
            // SAFETY: The target implements the selector and is retained by NativeMenu.
            unsafe {
                item.setTarget(Some(target.as_ref()));
                item.setAction(Some(sel!(baudetMenuAction:)));
            }
            item
        });
        let add_menu = || {
            let item = NSMenuItem::new(mtm);
            let menu = NSMenu::new(mtm);
            bar.addItem(&item);
            item.setSubmenu(Some(&menu));
            (item, menu)
        };
        let view = add_menu();
        for item in &items[1..4] {
            view.1.addItem(item);
        }
        view.1.addItem(&NSMenuItem::separatorItem(mtm));
        for item in &items[4..] {
            view.1.addItem(item);
        }
        let help = add_menu();
        help.1.addItem(&items[0]);
        app.setHelpMenu(Some(&help.1));
        // SAFETY: The target implements the selector and is retained by NativeMenu.
        unsafe {
            about.setTarget(Some(target.as_ref()));
            about.setAction(Some(sel!(baudetStandardAbout:)));
        }
        let mut menu = Self { _target: target, actions, view, help, about, items, language: None, appearance: None };
        menu.sync(appearance);
        Some(menu)
    }

    pub(crate) fn next_action(&self) -> Option<Action> {
        self.actions.try_recv().ok()
    }

    pub(crate) fn sync(&mut self, appearance: Appearance) {
        let language = Texts::language();
        if self.language != Some(language) {
            for ((item, menu), key) in [(&self.view, Key::MenuAppearance), (&self.help, Key::MenuHelp)] {
                let title = NSString::from_str(Texts::get(key));
                item.setTitle(&title);
                menu.setTitle(&title);
            }
            self.about.setTitle(&NSString::from_str(Texts::get(Key::AboutTitle)));
            for (item, (key, _)) in self.items.iter().zip(ITEMS) {
                item.setTitle(&NSString::from_str(Texts::get(key)));
            }
            self.language = Some(language);
        }
        if self.appearance != Some(appearance) {
            for (item, (_, action)) in self.items.iter().zip(ITEMS) {
                if let Action::Appearance(option) = action {
                    item.setState(isize::from(option == appearance));
                }
            }
            self.appearance = Some(appearance);
        }
    }
}

fn about_credits(markdown: &str) -> String {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};

    let mut credits = String::new();
    let mut link = None;
    for event in Parser::new(markdown) {
        match event {
            Event::Text(text) | Event::Code(text) => credits.push_str(&text),
            Event::Start(Tag::Item) => credits.push_str("• "),
            Event::Start(Tag::Link { dest_url, .. }) => link = Some(dest_url),
            Event::End(TagEnd::Link) => {
                if let Some(url) = link.take() {
                    credits.push_str(" (");
                    credits.push_str(&url);
                    credits.push(')');
                }
            }
            Event::End(TagEnd::Paragraph | TagEnd::List(_)) => credits.push_str("\n\n"),
            Event::End(TagEnd::Item) | Event::HardBreak => credits.push('\n'),
            Event::SoftBreak => credits.push(' '),
            _ => {}
        }
    }
    credits.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::about_credits;

    #[test]
    fn given_markdown_credits_when_rendered_in_the_native_panel_then_the_copy_and_link_are_preserved() {
        let credits = about_credits("**Baudet** uses [oMLX](https://example.test).\n\n- *Local models*\n- Tool calls");
        assert_eq!(credits, "Baudet uses oMLX (https://example.test).\n\n• Local models\n• Tool calls");
    }
}
