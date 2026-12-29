use std::error::Error;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use objc2::{rc::autoreleasepool, rc::Retained, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSEventMask};
use objc2_foundation::{ns_string, NSDate};
use vst3_host::{plugin::ControlLink, Plugin, PluginWindow};

use super::{instrument::observe_edits, preset_changes::PresetChanges};

pub(super) struct Editor {
    window: PluginWindow,
    link: ControlLink,
    app: Retained<NSApplication>,
    plugin: Arc<Mutex<Plugin>>,
    playing: Arc<Mutex<bool>>,
}

impl Editor {
    pub(super) fn application() -> Result<Retained<NSApplication>, Box<dyn Error>> {
        let main = MainThreadMarker::new().ok_or("The VST3 editor must run on the main thread")?;
        let app = NSApplication::sharedApplication(main);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.finishLaunching();
        Ok(app)
    }

    pub(super) fn open(
        app: Retained<NSApplication>,
        plugin: Arc<Mutex<Plugin>>,
        playing: Arc<Mutex<bool>>,
    ) -> Result<Self, Box<dyn Error>> {
        let (link, name) = {
            let plugin = plugin.lock().map_err(|_| "VST3 plugin lock poisoned")?;
            let link = plugin.control_link().ok_or("No VST3 editor control link")?;
            (link, plugin.info().name.clone())
        };
        let mut window = PluginWindow::with_link(plugin.clone(), Some((link.clone(), name)));
        window.open()?;
        app.activate();
        Ok(Self {
            window,
            link,
            app,
            plugin,
            playing,
        })
    }

    pub(super) fn run(
        &mut self,
        server_finished: impl Fn() -> bool,
        changes: &mut PresetChanges,
        mut service_instrument: impl FnMut(&mut PresetChanges),
    ) -> vst3_host::Result<()> {
        while !server_finished() && !self.window.closed_by_user() {
            autoreleasepool(|_| -> vst3_host::Result<()> {
                self.link.service();
                service_instrument(changes);
                // Lifecycle requests can reconfigure the processor. Service them between
                // runs; the editor itself uses the separate control link during playback.
                if let Ok(playing) = self.playing.try_lock() {
                    if !*playing {
                        if let Ok(mut plugin) = self.plugin.try_lock() {
                            observe_edits(&mut plugin, changes)?;
                        }
                    }
                }
                self.window.service_platform_events()?;
                let until = NSDate::dateWithTimeIntervalSinceNow(0.02);
                // The string value of NSDefaultRunLoopMode.
                let mode = ns_string!("kCFRunLoopDefaultMode");
                while let Some(event) = self.app.nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&until),
                    mode,
                    true,
                ) {
                    self.app.sendEvent(&event);
                }
                self.app.updateWindows();
                Ok(())
            })?;
        }
        self.window.close();
        Ok(())
    }

    pub(super) fn save_vstpreset(&self, path: &Path) -> io::Result<()> {
        self.link.service();
        let mut plugin = self
            .plugin
            .lock()
            .map_err(|_| io::Error::other("VST3 plugin lock poisoned"))?;
        plugin.service_host_requests().map_err(io::Error::other)?;
        plugin.save_vstpreset(path).map_err(io::Error::other)
    }
}
