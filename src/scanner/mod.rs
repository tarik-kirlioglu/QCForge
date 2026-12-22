use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::cli::ToolFilter;
use crate::error::{QcForgeError, Result};

#[derive(Debug)]
pub enum DetectedFile {
    SamtoolsStats(PathBuf),
    BcftoolsStats(PathBuf),
    FastqcZip(PathBuf),
}

impl DetectedFile {
    fn path(&self) -> &Path {
        match self {
            Self::SamtoolsStats(p) | Self::BcftoolsStats(p) | Self::FastqcZip(p) => p,
        }
    }

    fn is_from(&self, tool: ToolFilter) -> bool {
        matches!(
            (self, tool),
            (Self::SamtoolsStats(_), ToolFilter::Samtools)
                | (Self::BcftoolsStats(_), ToolFilter::Bcftools)
                | (Self::FastqcZip(_), ToolFilter::Fastqc)
        )
    }
}

#[derive(Debug)]
pub enum RawFile {
    Bam(PathBuf),
    Vcf(PathBuf),
    Fastq(PathBuf),
}

pub fn scan_raw_files(dir: &Path, max_depth: usize) -> Result<Vec<RawFile>> {
    if !dir.is_dir() {
        return Err(QcForgeError::NoFilesFound(dir.display().to_string()));
    }

    let mut raw_files = Vec::new();
    walk_dir_raw(dir, max_depth, 0, &mut raw_files)?;
    Ok(raw_files)
}

fn walk_dir_raw(
    dir: &Path,
    max_depth: usize,
    current_depth: usize,
    results: &mut Vec<RawFile>,
) -> Result<()> {
    if current_depth > max_depth {
        return Ok(());
    }

    let entries = fs::read_dir(dir)?;

    for entry in entries {
        let entry = entry?;
        let path = entry.path();

        if path.is_dir() {
            walk_dir_raw(&path, max_depth, current_depth + 1, results)?;
        } else if path.is_file() {
            if let Some(raw) = classify_raw_file(&path) {
                results.push(raw);
            }
        }
    }

    Ok(())
}

fn classify_raw_file(path: &Path) -> Option<RawFile> {
    let filename = path.file_name()?.to_str()?;
    let lower = filename.to_lowercase();

    if lower.ends_with(".bam") {
        return Some(RawFile::Bam(path.to_path_buf()));
    }

    if lower.ends_with(".vcf") || lower.ends_with(".vcf.gz") || lower.ends_with(".bcf") {
        return Some(RawFile::Vcf(path.to_path_buf()));
    }

    if lower.ends_with(".fastq.gz")
        || lower.ends_with(".fastq")
        || lower.ends_with(".fq.gz")
        || lower.ends_with(".fq")
    {
        return Some(RawFile::Fastq(path.to_path_buf()));
    }

    None
}

/// Find the QC files to load: everything under `dir`, plus the `generated`
/// stats files, which may live elsewhere when `--output-dir` is used.
/// `filter` restricts the result to a single tool.
pub fn discover(
    dir: &Path,
    max_depth: usize,
    generated: &[PathBuf],
    filter: Option<ToolFilter>,
) -> Result<Vec<DetectedFile>> {
    if !dir.is_dir() {
        return Err(QcForgeError::NoFilesFound(dir.display().to_string()));
    }

    let mut detected = Vec::new();
    walk_dir(dir, max_depth, 0, &mut detected)?;

    let mut seen = HashSet::new();
    for file in &detected {
        seen.insert(fs::canonicalize(file.path())?);
    }
    for path in generated {
        if seen.insert(fs::canonicalize(path)?) {
            detected.extend(classify_file(path));
        }
    }

    if let Some(tool) = filter {
        detected.retain(|file| file.is_from(tool));
    }

    if detected.is_empty() {
        return Err(QcForgeError::NoFilesFound(dir.display().to_string()));
    }

    Ok(detected)
}

fn walk_dir(
    dir: &Path,
    max_depth: usize,
    current_depth: usize,
    results: &mut Vec<DetectedFile>,
) -> Result<()> {
    if current_depth > max_depth {
        return Ok(());
    }

    let entries = fs::read_dir(dir)?;

    for entry in entries {
        let entry = entry?;
        let path = entry.path();

        if path.is_dir() {
            walk_dir(&path, max_depth, current_depth + 1, results)?;
        } else if path.is_file() {
            if let Some(detected) = classify_file(&path) {
                results.push(detected);
            }
        }
    }

    Ok(())
}

fn classify_file(path: &Path) -> Option<DetectedFile> {
    let filename = path.file_name()?.to_str()?;

    // FastQC zip detection by filename pattern
    if filename.ends_with("_fastqc.zip") {
        return Some(DetectedFile::FastqcZip(path.to_path_buf()));
    }

    // For text files, check content header
    if let Ok(header) = read_header(path, 10) {
        if header.contains("This file was produced by samtools stats") {
            return Some(DetectedFile::SamtoolsStats(path.to_path_buf()));
        }
        if header.contains("This file was produced by bcftools stats") {
            return Some(DetectedFile::BcftoolsStats(path.to_path_buf()));
        }
    }

    None
}

fn read_header(path: &Path, max_lines: usize) -> std::result::Result<String, std::io::Error> {
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0u8; 4096];
    let n = file.read(&mut buf)?;
    let content = String::from_utf8_lossy(&buf[..n]);

    let header: String = content
        .lines()
        .take(max_lines)
        .collect::<Vec<_>>()
        .join("\n");

    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMTOOLS: &str = "# This file was produced by samtools stats (1.22)\n";
    const BCFTOOLS: &str = "# This file was produced by bcftools stats (1.13)\n";

    /// Fresh `in/` and `out/` directories, removed on drop.
    struct TestDirs(PathBuf);

    impl TestDirs {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("qcforge_scan_{}_{}", name, std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("in")).unwrap();
            fs::create_dir_all(root.join("out")).unwrap();
            Self(root)
        }

        fn input(&self) -> PathBuf {
            self.0.join("in")
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.0.join(rel);
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for TestDirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_discover_includes_generated_files_outside_input() {
        let dirs = TestDirs::new("outside");
        dirs.write("in/old.stats", SAMTOOLS);
        let new = dirs.write("out/new.stats", SAMTOOLS);

        let found = discover(&dirs.input(), 5, std::slice::from_ref(&new), None).unwrap();

        assert_eq!(found.len(), 2);
        assert!(found
            .iter()
            .any(|f| matches!(f, DetectedFile::SamtoolsStats(p) if *p == new)));
    }

    #[test]
    fn test_discover_does_not_duplicate_generated_files_inside_input() {
        let dirs = TestDirs::new("inside");
        dirs.write("in/a.stats", SAMTOOLS);
        // Same file, spelled differently
        let generated = vec![dirs.0.join("out/../in/a.stats")];

        let found = discover(&dirs.input(), 5, &generated, None).unwrap();

        assert_eq!(found.len(), 1);
    }

    #[test]
    fn test_discover_filter_keeps_only_selected_tool() {
        let dirs = TestDirs::new("filter");
        dirs.write("in/a.stats", SAMTOOLS);
        dirs.write("in/a.vcf.stats", BCFTOOLS);
        dirs.write("in/a_fastqc.zip", "");

        let found = discover(&dirs.input(), 5, &[], Some(ToolFilter::Bcftools)).unwrap();

        assert_eq!(found.len(), 1);
        assert!(matches!(found[0], DetectedFile::BcftoolsStats(_)));
    }

    #[test]
    fn test_discover_errors_when_filter_matches_nothing() {
        let dirs = TestDirs::new("filter_empty");
        dirs.write("in/a.stats", SAMTOOLS);

        let result = discover(&dirs.input(), 5, &[], Some(ToolFilter::Fastqc));

        assert!(matches!(result, Err(QcForgeError::NoFilesFound(_))));
    }
}
