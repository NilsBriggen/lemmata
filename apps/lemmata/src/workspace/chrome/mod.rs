//! The editor screen's frame: Toolbar.svelte, Sidebar.svelte with Tree.svelte and Outline.svelte,
//! TabStrip.svelte, EditorToolbar.svelte, the status bar of App.svelte, and their menus.

mod edit_bar;
mod files;
mod menus;
mod outline;
mod rail;
mod status;
mod tabs;
#[cfg(test)]
mod tests;
mod toolbar;

pub use self::edit_bar::edit_bar;
pub use self::files::files_panel;
pub use self::menus::menus;
pub use self::outline::{OutlineMeta, outline_panel};
pub use self::rail::rail;
pub use self::status::status_bar;
pub use self::tabs::tabs;
pub use self::toolbar::toolbar;
