//! One encrypted record per device, independent of IP changes and other open windows.
use super::{
    Device, Model,
    listing::{DEFAULT_COLUMNS, valid_columns},
    model::directory,
};
use eframe::egui::{Context, ViewportInfo};
use mixr_runtime::vault;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub(super) const DEFAULT_SIZE: [f32; 2] = [960., 610.];
pub(super) const MIN_SIZE: [f32; 2] = [660., 460.];
type Record = (Option<String>, [f32; 2], [f32; 3], Vec<String>);

pub(super) struct Preferences {
    pub directory: Option<String>,
    pub columns: [f32; 3],
    pub favorites: Vec<String>,
    size: [f32; 2],
    initial_size: [f32; 2],
    file: Option<PathBuf>,
    changed: Option<Instant>,
}

fn valid_size([w, h]: [f32; 2]) -> bool {
    (MIN_SIZE[0]..=16384.).contains(&w) && (MIN_SIZE[1]..=16384.).contains(&h)
}

fn normal_size(view: &ViewportInfo) -> Option<[f32; 2]> {
    if view.minimized == Some(true) || view.maximized == Some(true) || view.fullscreen == Some(true)
    {
        return None;
    }
    let size = view.inner_rect?.size().into();
    valid_size(size).then_some(size)
}

fn record_path(device: &Device) -> Option<PathBuf> {
    if !mixr_core::fingerprint(&device.fingerprint) {
        return None;
    }
    let id = device.fingerprint.to_ascii_lowercase();
    Some(vault::home().ok()?.join(format!("files-{id}.v1")))
}

pub(crate) fn forget(device: &Device) -> std::io::Result<()> {
    if let Some(file) = record_path(device)
        && let Err(error) = std::fs::remove_file(file)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error);
    }
    Ok(())
}

impl Preferences {
    pub fn load(device: &Device, preview: bool) -> Self {
        Self::read(if preview { None } else { record_path(device) })
    }

    fn read(file: Option<PathBuf>) -> Self {
        let (last, size, columns, favorites) = file
            .as_ref()
            .and_then(|path| vault::load::<Record>(path).ok())
            .unwrap_or((None, DEFAULT_SIZE, DEFAULT_COLUMNS, Vec::new()));
        let size = if valid_size(size) { size } else { DEFAULT_SIZE };
        Self {
            directory: last.and_then(|path| directory(&path).ok()),
            size,
            initial_size: size,
            columns: if valid_columns(columns) {
                columns
            } else {
                DEFAULT_COLUMNS
            },
            favorites: favorites
                .into_iter()
                .filter_map(|path| directory(&path).ok())
                .filter(|path| !path.is_empty())
                .collect(),
            file,
            changed: None,
        }
    }

    // Changing the viewport builder each frame would fight interactive resizing.
    pub fn initial_size(&self) -> [f32; 2] {
        self.initial_size
    }

    pub fn update(
        &mut self,
        ctx: &Context,
        model: &Model,
        columns: [f32; 3],
        favorites: &[String],
    ) {
        if self.file.is_none() {
            return;
        }
        let size = ctx
            .input(|i| normal_size(i.viewport()))
            .unwrap_or(self.size);
        // The first drive list can be transient while restoring the actual folder.
        if model.connected
            && model.revision != 0
            && !model.busy()
            && self.directory.as_ref() != Some(&model.path)
        {
            self.directory = Some(model.path.clone());
            self.changed = Some(Instant::now());
        }
        if self.size != size || self.columns != columns {
            self.size = size;
            self.columns = columns;
            self.changed = Some(Instant::now());
        }
        if self.favorites != favorites {
            favorites.clone_into(&mut self.favorites);
            self.changed = Some(Instant::now());
        }
        if self
            .changed
            .is_some_and(|at| at.elapsed() >= Duration::from_millis(400))
        {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        if let Some(file) = &self.file
            && self.changed.take().is_some()
        {
            let record = (&self.directory, self.size, self.columns, &self.favorites);
            let _ = vault::save(file, &record);
        }
    }
}

impl Drop for Preferences {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;
    use eframe::egui::{Pos2, RawInput, Rect, vec2};

    #[test]
    fn closing_flushes_the_last_confirmed_directory_and_normal_size() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let file = tmp.path().join("files.v1");
        let device = Device {
            fingerprint: "A".repeat(64),
            ..Device::default()
        };
        assert!(Preferences::load(&device, true).file.is_none());
        let mut model = Model::open(&Store::new(true), &device, None);
        let mut prefs = Preferences::read(Some(file.clone()));
        let columns = [0.41, 0.64, 0.8];
        let favorites = [r"D:\项目".to_owned(), r"E:\".to_owned()];
        let mut raw = RawInput::default();
        let ctx = Context::default();
        raw.viewports.get_mut(&raw.viewport_id).unwrap().inner_rect =
            Some(Rect::from_min_size(Pos2::ZERO, vec2(1200., 750.)));
        model.list(favorites[0].clone());
        let _ = ctx.run(raw.clone(), |ctx| {
            prefs.update(ctx, &model, columns, &favorites)
        });
        assert_eq!(prefs.initial_size(), DEFAULT_SIZE);
        let viewport = raw.viewports.get_mut(&raw.viewport_id).unwrap();
        viewport.maximized = Some(true);
        viewport.inner_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.)));
        model.connected = false;
        model.path.clear();
        let _ = ctx.run(raw, |ctx| prefs.update(ctx, &model, columns, &favorites));
        drop(prefs);
        let reloaded = Preferences::read(Some(file));
        assert_eq!(reloaded.directory.as_deref(), Some(r"D:\项目"));
        assert_eq!(reloaded.initial_size(), [1200., 750.]);
        assert_eq!(reloaded.columns, columns);
        assert_eq!(reloaded.favorites, favorites);
        Ok(())
    }

    #[test]
    fn invalid_values_do_not_survive_loading() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let file = tmp.path().join("files.v1");
        let record: Record = (
            Some(r"..\relative".into()),
            [1., 0.],
            [0.7, 0.2, 0.8],
            vec![r"\\host\folder".into(), String::new(), "d:/ok".into()],
        );
        vault::save(&file, &record)?;
        let prefs = Preferences::read(Some(file));
        assert_eq!(prefs.directory, None);
        assert_eq!(prefs.initial_size(), DEFAULT_SIZE);
        assert_eq!(prefs.columns, DEFAULT_COLUMNS);
        assert_eq!(prefs.favorites, [r"D:\ok"]);
        Ok(())
    }
}
