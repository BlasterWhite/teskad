# Patch to iced_wgpu 0.14.0

This folder is a copy of `iced_wgpu` 0.14.0 with one change, in
`src/window/compositor.rs`. `Cargo.toml` at the repository root points the
dependency here with `[patch.crates-io]`.

## Origin

- Crate: `iced_wgpu` 0.14.0, from crates.io.
- Checksum in `Cargo.lock` (read at 650d0403^, before the vendoring commit):
  `ff144a999b0ca0f8a10257934500060240825c42e950ec0ebee9c8ae30561c13`.
- Source compared against: `~/.cargo/registry/src/*/iced_wgpu-0.14.0/`.

## Differences from the original

1. `src/window/compositor.rs`: the patch below (original lines 107 to 129).
2. Three files of the crates.io package are not copied, because Cargo does not
   need them: `.cargo_vcs_info.json`, `Cargo.lock` and `Cargo.toml.orig`.

Nothing else differs. `Cargo.toml`, `README.md` and every other file under
`src/` are byte for byte the ones in the package (`diff -rq` between the two
folders lists only the files above). `Cargo.toml` is the one `cargo package`
produced, left as it came.

## The patch

```diff
diff --git a/src/window/compositor.rs b/src/window/compositor.rs
index f612c80f..e4024a88 100644
--- a/src/window/compositor.rs
+++ b/src/window/compositor.rs
@@ -104,9 +104,23 @@ impl Compositor {
 
                 log::info!("Available formats: {formats:#?}");
 
-                let mut formats = formats.filter(|format| {
-                    format.required_features() == wgpu::Features::empty()
+                // Teskad patch: skip the 10-bit formats, whose alpha has 2
+                // bits (4 levels). Mesa lists `Rgb10a2Unorm` before
+                // `Bgra8Unorm` on Wayland, and a transparent window drawn in it
+                // moves in steps. They stay a last resort.
+                let mut formats = formats
+                    .filter(|format| {
+                        format.required_features() == wgpu::Features::empty()
+                    })
+                    .collect::<Vec<_>>();
+                formats.sort_by_key(|format| {
+                    matches!(
+                        format,
+                        wgpu::TextureFormat::Rgb10a2Unorm
+                            | wgpu::TextureFormat::Rgb10a2Uint
+                    )
                 });
+                let mut formats = formats.into_iter();
 
                 let format = if color::GAMMA_CORRECTION {
                     formats.find(wgpu::TextureFormat::is_srgb)
```

It is the output of `git diff --no-index` between the crates.io file and this
one, with the paths shortened.

## Why

On Mesa Vulkan under Wayland (Intel Alder Lake), the surface offers its formats
in this order:

```
[Bgra8UnormSrgb, Rgba8UnormSrgb, Rgba16Unorm, Rgb10a2Unorm, Bgra8Unorm, Rgba8Unorm]
```

iced_wgpu takes the first format that needs no feature and is not sRGB (the
build is not gamma-corrected). That is `Rgb10a2Unorm`: 10 bits per colour
channel but only 2 bits of alpha, four levels. Teskad's window opacity
(Settings > Appearance, 50 to 100%) is drawn through that alpha, so it stays
solid down to about 83% and then moves in steps. The patch sorts the 10-bit
formats last, so `Bgra8Unorm` is chosen here.

## Redoing the patch on an iced upgrade

1. Bump iced in the workspace `Cargo.toml`, and run `cargo update -p iced_wgpu`
   (or `cargo fetch`) so the new version is in the registry cache.
2. Replace this folder with the new package, keeping `PATCH.md` and
   `ISSUE-DRAFT.md`:
   `cp -r ~/.cargo/registry/src/*/iced_wgpu-<new>/. vendor/iced_wgpu/`, then
   delete `.cargo_vcs_info.json`, `Cargo.lock` and `Cargo.toml.orig`.
3. Look at the format selection in `src/window/compositor.rs` (search for
   `required_features`). If it still takes the first non-sRGB format without
   looking at alpha, apply the hunk above by hand; line numbers will have moved.
4. Update the version, the checksum, the line range and the diff in this file.
   The diff must equal `git diff --no-index <crates.io source> vendor/iced_wgpu`
   apart from the three files listed above.
5. Update the comment above `[patch.crates-io]` if the version changed.

## Knowing when it is no longer needed

If iced fixes this upstream (see `ISSUE-DRAFT.md`), remove the patch: delete
`vendor/iced_wgpu` and the `[patch.crates-io]` section, and run `cargo update
-p iced_wgpu`. To check without removing it first, build a copy of the
repository without the patch and read the `[surface]` lines Teskad prints to
stderr and to `teskad.log` at start. If the format it draws with is an 8-bit
alpha one (`Bgra8Unorm` or `Rgba8Unorm`) on a machine whose surface offers
`Rgb10a2Unorm` before them, the patch is useless.
