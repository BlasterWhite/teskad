# Draft issue for iced-rs/iced (not posted)

**Title:** wgpu surface format: a transparent window can get a 2-bit-alpha format (`Rgb10a2Unorm`) on Mesa/Wayland

## Environment

- iced 0.14 / iced_wgpu 0.14.0 (crates.io checksum `ff144a999b0ca0f8a10257934500060240825c42e950ec0ebee9c8ae30561c13`)
- Linux, Wayland, Mesa Vulkan driver, Intel Alder Lake (ADL) integrated GPU
- Window created with `transparent: true`, drawn with a background whose alpha is changed at run time

## What happens

The surface reports its formats in this order:

```
[Bgra8UnormSrgb, Rgba8UnormSrgb, Rgba16Unorm, Rgb10a2Unorm, Bgra8Unorm, Rgba8Unorm]
```

In `wgpu/src/window/compositor.rs`, the compositor keeps the formats that
need no extra feature and, when the build is not gamma-corrected, takes the
first one that is not sRGB. Here that is `Rgb10a2Unorm`: 10 bits per colour
channel, 2 bits of alpha.

With 2 bits of alpha the window has four opacity levels. Changing the
background alpha from 50% to 100% in small steps does not change what is
on screen until the value crosses a threshold: the window looks solid down to
about 83%, then moves in visible steps.

## Expected

When the window is transparent, the format choice should not give up alpha
depth. `Bgra8Unorm` (8 bits of alpha) is in the list, and the window would
fade smoothly with it.

## Proposed change

Skip the 10-bit formats while any other candidate is available, and keep them
as a last resort. This is what we run in a vendored copy:

```diff
@@ -104,9 +104,18 @@ impl Compositor {
 
                 log::info!("Available formats: {formats:#?}");
 
-                let mut formats = formats.filter(|format| {
-                    format.required_features() == wgpu::Features::empty()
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
```

`sort_by_key` is stable, so the order of the other formats does not change. The
rest of the function is untouched.

If you would rather not change the default for opaque windows, the same sort
can be applied only when the window settings ask for `transparent`. I can send
a pull request for either.

## Notes

- The patch was only tested on the hardware above.
- `[surface]` lines in our own log show the offered formats and the one
  chosen, which is how we found this.
