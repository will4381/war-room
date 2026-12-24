//! The parts of macOS that GPUI does not cover: the menu bar item, and the Dock icon of an unbundled build.

use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, sel,
};
use objc2_app_kit::{
    NSApplication, NSCellImagePosition, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSBundle, NSData, NSObject, NSSize, NSString, ns_string};

/// The original white smile on black at twice the display resolution.
const MARK: &[u8] = include_bytes!("../../../assets/MenuIcon@2x.png");
const ICON: &[u8] = include_bytes!("../../../assets/AppIcon.icns");
/// Longer titles would stretch the menu across the screen.
const MAX_TITLE_CHARS: usize = 56;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Box<dyn Fn(usize)>]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(select:))]
        fn select(&self, sender: &NSMenuItem) {
            (self.ivars())(sender.tag() as usize);
        }
    }
);

/// The mark in the menu bar. Its menu lists what waits for the user, then the fixed `actions`.
pub struct MenuBar {
    item: Retained<NSStatusItem>,
    target: Retained<MenuTarget>,
    mtm: MainThreadMarker,
}

impl MenuBar {
    /// `on_select` receives the index of the chosen row, counted through `rows` and then `actions`.
    /// AppKit calls it from the run loop, never during another GPUI update.
    pub fn new(on_select: impl Fn(usize) + 'static) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let target = MenuTarget::alloc(mtm).set_ivars(Box::new(on_select));
        // SAFETY: `NSObject`'s `init` has this signature.
        let target: Retained<MenuTarget> = unsafe { msg_send![super(target), init] };
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(MARK))?;
        image.setSize(NSSize::new(18.0, 18.0));
        // A template would turn the smile and its black background into one solid square.
        image.setTemplate(false);
        let button = item.button(mtm)?;
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageLeading);
        button.setToolTip(Some(ns_string!("War Room")));
        Some(Self { item, target, mtm })
    }

    /// `waiting` is shown beside the mark, unless it is zero.
    pub fn set(&self, waiting: usize, rows: &[&str], actions: &[&str]) {
        if let Some(button) = self.item.button(self.mtm) {
            let title = if waiting == 0 {
                String::new()
            } else {
                format!(" {waiting}")
            };
            button.setTitle(&NSString::from_str(&title));
        }
        let menu = NSMenu::new(self.mtm);
        for (tag, title) in rows.iter().chain(actions).enumerate() {
            if tag == rows.len() && tag > 0 {
                menu.addItem(&NSMenuItem::separatorItem(self.mtm));
            }
            let mut title = title.replace('\n', " ");
            if let Some((end, _)) = title.char_indices().nth(MAX_TITLE_CHARS) {
                title.truncate(end);
                title.push('…');
            }
            let item = NSMenuItem::new(self.mtm);
            item.setTitle(&NSString::from_str(&title));
            item.setTag(tag as isize);
            // SAFETY: `MenuTarget` implements `select:` and outlives the menu, which the status item owns.
            unsafe {
                item.setTarget(Some(&self.target));
                item.setAction(Some(sel!(select:)));
            }
            menu.addItem(&item);
        }
        self.item.setMenu(Some(&menu));
    }
}

impl Drop for MenuBar {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

/// A bundled build has its icon in `Info.plist`. `cargo run` does not, so the Dock would show a blank one.
pub fn set_dock_icon() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if NSBundle::mainBundle().bundleIdentifier().is_some() {
        return;
    }
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON));
    // SAFETY: The image is valid, and `None` would restore the default icon.
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(image.as_deref()) };
}
