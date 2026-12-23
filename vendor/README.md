# Vendored Blood packages

Copied from <https://github.com/anomalyco/blood> (`pkg/ui`, `pkg/abi`, `pkg/svg`, `pkg/color`,
`pkg/xml`) at commit `1eeab2abb55352dd10fe6eee756c4941f7100000`, for Blood 0.0.19. MIT, © Anomaly:
[LICENSE](LICENSE). The generated Wayland bindings in `ui/linux/third_party` carry their own notices.

**Why a copy.** `ui` uses inline assembly, which Blood only allows in a workspace's own packages, and
Shōkai needs the changes below. `abi` is what `ui` depends on; `svg` draws icons, with `color` and `xml`.

**Removed.** All tests (`*_tests.blood`, `*_test.c`, `smoke_*`) and `AGENTS.md` files; `ui`'s `android`, `ios`, `web`, `terminal`, `desktop`, `inbox` and
`examples`; the `batches`, `test_deps` and `test_caps` entries of the manifests.

**To update.** Diff this folder against the commit above, copy the new version, remove the same
things, and reapply the diff. `package.blood` lists every C file.

## Patches

Linux is tested on X11 (Xvfb) and Wayland (headless sway). The macOS side was written without a Mac
and **has never been compiled**. Windows only has stubs, so that it links.

### Input
- Right and middle buttons and modifiers on every pointer event (`x11_linux.c`, `wayland_linux.c`,
  `shell_linux.c`), and horizontal wheel on both.
- A precise wheel on Wayland. Scroll events that wait together are added up.
- Dead keys and Compose, through xkbcommon (`shell_linux.c`).
- Wayland input methods: text-input-v3 bindings, and `View.text_input(caret)`, which turns the input
  method on for an `on_input` node and says where its candidates go. No X11 input methods.

- `View.key_idle`: a shortcut that a focused text field takes first. `View.no_tab`: a control Tab passes over.
- `View.tip(text)` and `View.tipped()`: hints for controls, and the one under the pointer.
- `Cmds.scroll(key, to)`, for scrollbars. Scrolling redraws when something asked `View.placed`.
- `View.scope` hands what `View.placed` knows to the child and back; it never worked inside one.

### Pointer shapes
- `View.cursor(shape)`, `Scene.cursor` and `ui_shell` hooks: X11 cursor-font shapes, Wayland
  cursor-shape-v1, NSCursor.

### Windows and desktop (`desktop.blood`, `linux/desktop_linux.c`, `mac/desktop_mac.m`)
- `Window.state` and `Window.set_maximized`. Upstream already takes an origin for a new window, on X11 only.
- `linux/lazy_linux.{h,c}`: wgpu, HarfBuzz, Fontconfig, FreeType and D-Bus are loaded when a window first needs them.
- A notch of the wheel is 62 points on Linux, not 24 (`shell_linux.h`).
- `ui.warm`: loads the graphics driver on a thread before the first window. One wgpu instance, Vulkan only, serves
  every window, and the pipelines are built in parallel (`wgpu_linux.c`).
- `Window.start_move`: a title bar the app draws moves the window (X11, Wayland, macOS; not Windows).
- `Runner.focus_in`, `Scene.focus_in`: whether the focus is on a node or inside it.
- `ui.color_scheme`, `ui.watch_color_scheme`, `ui.read_color_scheme`: the settings portal.
- `ui.reduce_motion`: the portal's `reduced-motion`, else GNOME's `enable-animations`.
- `ui.FileDialog.show`, `ui.file_answer`: the FileChooser portal, then zenity, then kdialog.
- `ui.font_families`: installed families, through Fontconfig.
- `Shell.fd` waits on the descriptor with epoll.
- X11 takes its scale from `Xft.dpi`; Wayland uses fractional-scale-v1 and viewporter. Cached text
  widths are dropped when the scale changes (`window/shell.blood`).

### Text and drawing
- A font name that ends in `:italic` gives the family's slanted face (`text_linux.c`, `wgpu_linux.c`; not on the Mac).
- Text may draw a pixel above and below its box, which cut the last row of a "g" (`text_linux.c`).
- `View.placed` answers in the draws that only look for who takes an input, and a node that layout moved is drawn again at once.
- Up to 16 more Fontconfig fallback faces, for measuring as well as drawing (`text_linux.c`).
- `View.placed(key)`: where a node was last laid out, to put a popover beside it. It works inside `View.scope` too.
- `Cmds.reveal(scroll, node)`: scrolls until a node inside is at the top.
- `View.image_tinted`: one white image drawn in any colour (`view.blood`, `slab/`, `gpu/encode.blood`).
- Short shaders for plain rectangles and for text at rest under a sharp clip (`shaders.wgsl.inc`,
  `wgpu_linux.c`). They halve the frame time of a full table under a software renderer.
- `Style.focus_ink`: the colour of a focus ring, and with it a wider ring that touches the node (`slab/slab.blood`, `gpu/encode.blood`).
- Containers with a click get the focus ring too, where they name themselves in `Style.focus_for` (`routing/projection.blood`).
