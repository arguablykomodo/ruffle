mod audio;
pub mod cli;
mod exporter;
mod player_ext;
mod progress;

use anyhow::{Result, anyhow};
use indicatif::ProgressBar;
use rayon::prelude::*;
use std::fs::create_dir_all;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use walkdir::{DirEntry, WalkDir};

use crate::audio::BufferAudioBackend;
use crate::cli::{FrameSelection, Opt};
use crate::exporter::{Exporter, Frame, MovieExport};
use crate::progress::ExporterProgress;

struct FrameIter {
    movie_export: MovieExport,
    i: u32,
    len: u32,
}

impl FrameIter {
    pub fn new(exporter: &Exporter, swf_path: &Path, skipframes: u32) -> Result<FrameIter> {
        let movie_export = exporter.start_exporting_movie(swf_path)?;
        for _ in 0..skipframes {
            movie_export.run_frame();
        }

        Ok(FrameIter {
            i: 0,
            len: movie_export.total_frames(),
            movie_export,
        })
    }

    pub fn len(&self) -> u32 {
        return self.len;
    }
}

impl Iterator for FrameIter {
    type Item = Result<Frame>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.i < self.len {
            self.i += 1;
            self.movie_export.run_frame();
            Some(self.movie_export.capture_frame())
        } else {
            None
        }
    }
}

fn find_files(root: &Path, with_progress: bool) -> Vec<DirEntry> {
    let progress = if with_progress {
        Some(ProgressBar::new_spinner())
    } else {
        None
    };
    let mut results = Vec::new();

    for entry in WalkDir::new(root)
        .follow_links(true)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let f_name = entry.file_name().to_string_lossy();

        if f_name.ends_with(".swf") {
            results.push(entry);
            if let Some(progress) = &progress {
                progress.set_message(format!("Searching for swf files... {}", results.len()));
            }
        }
    }

    if let Some(progress) = &progress {
        progress.finish_with_message(format!("Found {} swf files to export", results.len()));
    }

    results
}

/// Selects an appropriate writer based on extension. Only WAV is supported for now.
fn audio_writer(path: impl AsRef<Path>) -> Result<hound::WavWriter<io::BufWriter<std::fs::File>>> {
    if let Some(ext) = path.as_ref().extension() {
        if ext == "wav" {
            Ok(hound::WavWriter::create(
                path,
                BufferAudioBackend::WAV_SPEC,
            )?)
        } else {
            Err(anyhow!(
                "Unsupported audio extension: {}\nSupported extensions: WAV.",
                ext.display()
            ))
        }
    } else {
        Err(anyhow!(
            "Missing audio extension: {}\nSupported extensions: WAV.",
            path.as_ref().display()
        ))
    }
}

fn capture_single_swf(exporter: &Exporter, opt: &Opt) -> Result<()> {
    let is_single_frame = opt.frames.is_single_frame();
    let output = opt.output_path.clone().unwrap_or_else(|| {
        let mut result = PathBuf::new();
        result.set_file_name(opt.swf.file_stem().unwrap());
        if is_single_frame {
            result.set_extension("png");
        }
        result
    });

    if !is_single_frame {
        let _ = create_dir_all(&output);
    }

    let progress = ExporterProgress::new(opt, 1);

    let mut frames = FrameIter::new(exporter, &opt.swf, opt.skipframes)?;
    let frames_len = frames.len();

    progress.set_message(opt.swf.file_stem().unwrap().to_string_lossy().into_owned());

    if is_single_frame {
        let frame = frames.next().unwrap()?;
        if opt.output_path == Some(PathBuf::from("-")) {
            let mut bytes: Vec<u8> = Vec::new();
            frame
                .image
                .write_to(&mut io::Cursor::new(&mut bytes), image::ImageFormat::Png)
                .expect("Encoding failed");
            io::stdout()
                .write_all(bytes.as_slice())
                .expect("Writing to stdout failed");
        } else {
            frame.image.save(&output)?;
        }
    } else {
        let mut wav = opt
            .audio
            .as_ref()
            .map(|file| audio_writer(output.join(file)))
            .transpose()?;
        let digits = frames_len.to_string().len();
        for (i, frame) in frames.enumerate() {
            let frame = frame?;
            let mut path: PathBuf = (&output).into();
            path.push(format!("{i:0digits$}.png"));
            frame.image.save(&path)?;
            if let Some(ref mut wav) = wav {
                for sample in frame.audio {
                    wav.write_sample(sample)?;
                }
            }
        }
    }

    let message = if frames_len == 1 {
        if !opt.silent {
            Some(format!(
                "Saved first frame of {} to {}",
                opt.swf.to_string_lossy(),
                output.to_string_lossy()
            ))
        } else {
            None
        }
    } else {
        Some(format!(
            "Saved first {} frames of {} to {}",
            frames_len,
            opt.swf.to_string_lossy(),
            output.to_string_lossy()
        ))
    };

    if let Some(message) = message {
        progress.finish_with_message(message);
    }

    Ok(())
}

fn capture_multiple_swfs(exporter: &Exporter, opt: &Opt) -> Result<()> {
    let output = opt.output_path.clone().unwrap();
    let files = find_files(&opt.swf, !opt.silent);

    let progress = ExporterProgress::new(opt, files.len() as u64);

    files.par_iter().try_for_each(|file| -> Result<()> {
        progress.set_message(
            file.path()
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        if let Ok(mut frames) = FrameIter::new(exporter, file.path(), opt.skipframes) {
            let mut relative_path = file
                .path()
                .strip_prefix(&opt.swf)
                .unwrap_or_else(|_| file.path())
                .to_path_buf();

            if frames.len() == 1 {
                let mut destination: PathBuf = (&output).into();
                relative_path.set_extension("png");
                destination.push(relative_path);
                if let Some(parent) = destination.parent() {
                    let _ = create_dir_all(parent);
                }
                frames.next().unwrap()?.image.save(&destination)?;
            } else {
                let mut parent: PathBuf = (&output).into();
                relative_path.set_extension("");
                parent.push(&relative_path);
                let _ = create_dir_all(&parent);
                let mut wav = opt
                    .audio
                    .as_ref()
                    .map(|file| audio_writer(parent.join(file)))
                    .transpose()?;
                let digits = frames.len().to_string().len();
                for (i, frame) in frames.enumerate() {
                    let frame = frame?;
                    let mut destination = parent.clone();
                    destination.push(format!("{i:0digits$}.png"));
                    frame.image.save(&destination)?;
                    if let Some(ref mut wav) = wav {
                        for sample in frame.audio {
                            wav.write_sample(sample)?;
                        }
                    }
                }
            }
        }

        Ok(())
    })?;

    let message = match opt.frames {
        FrameSelection::Count(n) if n.get() == 1 => format!(
            "Saved first frame of {} files to {}",
            files.len(),
            output.to_string_lossy()
        ),
        FrameSelection::All => format!(
            "Saved all frames of {} files to {}",
            files.len(),
            output.to_string_lossy()
        ),
        FrameSelection::Count(n) => format!(
            "Saved first {} frames of {} files to {}",
            n,
            files.len(),
            output.to_string_lossy()
        ),
    };

    progress.finish_with_message(message);

    Ok(())
}

pub fn run_main(opt: Opt) -> Result<()> {
    let exporter = Exporter::new(&opt)?;

    if opt.swf.is_file() {
        capture_single_swf(&exporter, &opt)?;
    } else if !opt.swf.is_dir() {
        return Err(anyhow!(
            "Not a file or directory: {}",
            opt.swf.to_string_lossy()
        ));
    } else if opt.output_path.is_some() {
        capture_multiple_swfs(&exporter, &opt)?;
    } else {
        return Err(anyhow!(
            "Output directory is required when exporting multiple files."
        ));
    }

    Ok(())
}
