//! What iced will draw the window's surface in, written to the log at start.
//!
//! The window's opacity setting is the alpha of the window's backgrounds, and
//! what the desktop shows through them depends on the surface the GPU draws
//! to: its format, and the alpha mode the compositor is told. iced's wgpu
//! renderer picks both itself (`iced_wgpu::window::compositor`, 0.14) and
//! logs them through `log`, which nothing in the app listens to. So the choice
//! is made again here, from what the surface offers, by the same rule, and
//! written to stderr and to the log file at each start.
//!
//! The rule takes the first format that is not sRGB and needs no device
//! feature, in the order the driver lists them. On Mesa's Vulkan on Wayland
//! that is `Rgb10a2Unorm`: ten bits a colour and two of alpha, so a window
//! that is 85% opaque is drawn 67% opaque, and one at 83% or more is not
//! see-through at all. See [`alpha_levels`].

use iced::wgpu;
use iced::{Task, window};

use crate::message::Message;

/// A line in the log is prefixed with this.
const TAG: &str = "[surface]";

/// The task that, once the window is there, finds what iced's renderer drew
/// its surface with and writes it to stderr and the log file.
pub fn report(id: window::Id, host: hangar_core::host::Host) -> Task<Message> {
    if !cfg!(target_os = "linux") {
        return Task::none();
    }
    window::run(id, |window| probe(window)).then(move |lines| {
        for line in &lines {
            eprintln!("{line}");
            super::log_to_file(&host, line);
        }
        Task::none()
    })
}

/// The lines to log: the adapter, what the surface offers, and what iced picks
/// from it. A failure is a line too, never a panic.
fn probe(window: &dyn window::Window) -> Vec<String> {
    let (Ok(display), Ok(handle)) = (window.display_handle(), window.window_handle()) else {
        return vec![format!("{TAG} no window handle to look at the surface by")];
    };
    let target = wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: display.as_raw(),
        raw_window_handle: handle.as_raw(),
    };
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::from_env().unwrap_or_else(wgpu::Backends::all),
        ..Default::default()
    });
    // SAFETY: the handles are those of `window`, which lives for this call,
    // and the surface is dropped before it returns.
    let surface = match unsafe { instance.create_surface_unsafe(target) } {
        Ok(surface) => surface,
        Err(error) => return vec![format!("{TAG} cannot open the surface: {error}")],
    };
    let options = wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::from_env()
            .unwrap_or(wgpu::PowerPreference::HighPerformance),
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
    };
    let adapter = match iced::futures::executor::block_on(instance.request_adapter(&options)) {
        Ok(adapter) => adapter,
        Err(error) => return vec![format!("{TAG} no adapter for the surface: {error}")],
    };
    let info = adapter.get_info();
    let capabilities = surface.get_capabilities(&adapter);
    let mut lines = vec![
        format!(
            "{TAG} adapter: {} ({:?}, {:?}, driver {} {})",
            info.name, info.device_type, info.backend, info.driver, info.driver_info
        ),
        format!("{TAG} available formats: {:?}", capabilities.formats),
        format!(
            "{TAG} available alpha modes: {:?}",
            capabilities.alpha_modes
        ),
    ];
    match iced_choice(&capabilities.formats, &capabilities.alpha_modes) {
        Some((format, mode)) => {
            lines.push(format!(
                "{TAG} iced draws with: {format:?}, alpha mode {mode:?}, {}",
                match alpha_levels(format) {
                    Some(levels) => format!("{levels} levels of alpha"),
                    None => "a float alpha".to_owned(),
                }
            ));
            if alpha_levels(format).is_some_and(|levels| levels < 256) {
                lines.push(format!(
                    "{TAG} this format has too few levels of alpha for the window's \
                     opacity to vary smoothly: it moves in steps"
                ));
            }
            if mode == wgpu::CompositeAlphaMode::Auto || mode == wgpu::CompositeAlphaMode::Opaque {
                lines.push(format!(
                    "{TAG} the compositor is not told to read the alpha: the window stays opaque"
                ));
            }
        }
        None => lines.push(format!("{TAG} the surface offers no format")),
    }
    lines
}

/// The format and alpha mode `iced_wgpu` 0.14 settles on, from what the surface
/// offers: the first format that is not sRGB (iced is built with `web-colors`,
/// so it does not correct the gamma itself) and that needs no device feature,
/// else the first one listed; `PostMultiplied`, else `PreMultiplied`, else
/// `Auto`.
fn iced_choice(
    formats: &[wgpu::TextureFormat],
    alpha_modes: &[wgpu::CompositeAlphaMode],
) -> Option<(wgpu::TextureFormat, wgpu::CompositeAlphaMode)> {
    let format = formats
        .iter()
        .copied()
        .filter(|format| format.required_features() == wgpu::Features::empty())
        .find(|format| !format.is_srgb())
        .or_else(|| formats.first().copied())?;
    let mode = if alpha_modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
        wgpu::CompositeAlphaMode::PostMultiplied
    } else if alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        wgpu::CompositeAlphaMode::Auto
    };
    Some((format, mode))
}

/// How many different alphas a surface of this format can hold, or `None` for
/// a float one.
fn alpha_levels(format: wgpu::TextureFormat) -> Option<u32> {
    use wgpu::TextureFormat as F;
    match format {
        F::Rgb10a2Unorm | F::Rgb10a2Uint => Some(4),
        F::Bgra8Unorm | F::Bgra8UnormSrgb | F::Rgba8Unorm | F::Rgba8UnormSrgb => Some(256),
        F::Rgba16Unorm | F::Rgba16Float | F::Rgba32Float => None,
        _ => Some(256),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::CompositeAlphaMode::{Auto, Opaque, PostMultiplied, PreMultiplied};
    use wgpu::TextureFormat::{
        Bgra8Unorm, Bgra8UnormSrgb, Rgb10a2Unorm, Rgba8Unorm, Rgba8UnormSrgb, Rgba16Unorm,
    };

    /// What this project's Fedora GNOME Wayland machine (Mesa 26, Intel)
    /// lists, in that order: the bug report of a window that is not see-through
    /// down to 83% and then moves in steps.
    const MESA_WAYLAND: [wgpu::TextureFormat; 6] = [
        Bgra8UnormSrgb,
        Rgba8UnormSrgb,
        Rgba16Unorm,
        Rgb10a2Unorm,
        Bgra8Unorm,
        Rgba8Unorm,
    ];

    #[test]
    fn iced_takes_the_ten_bit_format_mesa_lists_before_the_eight_bit_one() {
        let (format, mode) = iced_choice(&MESA_WAYLAND, &[Opaque, PreMultiplied]).unwrap();
        assert_eq!(format, Rgb10a2Unorm);
        assert_eq!(mode, PreMultiplied);
        assert_eq!(alpha_levels(format), Some(4));
    }

    #[test]
    fn an_eight_bit_first_choice_has_alpha_to_spare() {
        let (format, _) = iced_choice(&[Bgra8Unorm, Bgra8UnormSrgb], &[Opaque]).unwrap();
        assert_eq!(format, Bgra8Unorm);
        assert_eq!(alpha_levels(format), Some(256));
    }

    #[test]
    fn the_alpha_mode_is_post_then_pre_then_auto() {
        let mode = |modes: &[_]| iced_choice(&[Bgra8Unorm], modes).unwrap().1;
        assert_eq!(
            mode(&[Opaque, PreMultiplied, PostMultiplied]),
            PostMultiplied
        );
        assert_eq!(mode(&[Opaque, PreMultiplied]), PreMultiplied);
        assert_eq!(mode(&[Opaque]), Auto);
    }

    #[test]
    fn a_two_bit_alpha_shows_a_percent_in_steps_from_83() {
        // What a 2-bit alpha does to each opacity of the setting: it rounds to
        // the nearest of 0, 1/3, 2/3, 1.
        let drawn = |percent: u32| (f64::from(percent) / 100.0 * 3.0).round() / 3.0;
        assert_eq!(drawn(100), 1.0);
        assert_eq!(drawn(84), 1.0);
        assert!(drawn(82) < 0.7);
        assert_eq!(drawn(75), drawn(60));
        assert!(drawn(49) < drawn(60));
    }

    #[test]
    fn the_first_listed_is_taken_when_every_format_is_srgb_or_needs_a_feature() {
        let (format, _) = iced_choice(&[Rgba8UnormSrgb, Rgba16Unorm], &[Opaque]).unwrap();
        assert_eq!(format, Rgba8UnormSrgb);
        assert!(iced_choice(&[], &[Opaque]).is_none());
    }
}
