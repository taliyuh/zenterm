//! `GLArea` that doesn't leak its picture.
//!
//! With Vulkan (see `renderer.rs`), GTK (seen in 4.22) shares each frame of a
//! `GLArea` with the renderer as a dmabuf. If the area is taken out of its
//! window while such a frame is still in use, GTK copies the frame into main
//! memory and then loses the copy: a few MiB for every pane, each time a tab is
//! split, rearranged or closed.
//! Giving the frames back first avoids both the copy and the leak.

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, gsk};
use std::cell::RefCell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TermArea {
        /// Frames the renderer may still hold.
        frames: RefCell<Vec<glib::WeakRef<gdk::DmabufTexture>>>,
        /// Told once, how large the area is.
        pub(super) on_sized: RefCell<Option<Box<dyn FnOnce(i32, i32)>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TermArea {
        const NAME: &'static str = "ZenTermArea";
        type Type = super::TermArea;
        type ParentType = gtk4::GLArea;
    }

    impl ObjectImpl for TermArea {}

    impl WidgetImpl for TermArea {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if width > 0 && height > 0 {
                if let Some(f) = self.on_sized.take() {
                    f(width, height);
                }
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let own = gtk4::Snapshot::new();
            self.parent_snapshot(&own);
            let Some(node) = own.to_node() else {
                return;
            };
            if let Some(frame) = frame_texture(&node) {
                let mut frames = self.frames.borrow_mut();
                frames.retain(|f| f.upgrade().is_some());
                frames.push(frame.downgrade());
            }
            snapshot.append_node(node);
        }

        fn unrealize(&self) {
            for frame in self.frames.take().iter().filter_map(|f| f.upgrade()) {
                // SAFETY: the area is leaving the window, so the frame is never
                // drawn again. Disposing twice is allowed: GTK disposes of it
                // once more when the renderer lets go.
                unsafe { frame.run_dispose() };
            }
            self.parent_unrealize();
        }
    }

    impl GLAreaImpl for TermArea {
        /// What GTK does by default. gtk-rs's call to that default (0.10, 0.11)
        /// never drops the context it returns.
        fn create_context(&self) -> Option<gdk::GLContext> {
            let area = self.obj();
            let context = area.native()?.surface()?.create_gl_context();
            let context = context.and_then(|c| c.realize().map(|()| c));
            context.map_err(|e| area.set_error(Some(&e))).ok()
        }
    }

    /// The dmabuf in the node a `GLArea` draws: a texture, flipped.
    fn frame_texture(node: &gsk::RenderNode) -> Option<gdk::DmabufTexture> {
        let mut node = node.clone();
        while let Some(t) = node.downcast_ref::<gsk::TransformNode>() {
            node = t.child();
        }
        let texture = node.downcast_ref::<gsk::TextureNode>()?.texture();
        texture.downcast().ok()
    }
}

glib::wrapper! {
    pub struct TermArea(ObjectSubclass<imp::TermArea>)
        @extends gtk4::GLArea, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for TermArea {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl TermArea {
    /// Calls `f` with the area's first size, as soon as the layout is known.
    /// `GLArea::resize` comes later: after the graphics are set up.
    pub fn connect_first_size(&self, f: impl FnOnce(i32, i32) + 'static) {
        self.imp().on_sized.replace(Some(Box::new(f)));
    }
}
