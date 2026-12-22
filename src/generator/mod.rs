use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{QcForgeError, Result};
use crate::scanner::RawFile;

/// Check if a command is available in PATH
fn check_tool(name: &str) -> Result<()> {
    Command::new("which")
        .arg(name)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .ok_or_else(|| {
            QcForgeError::Terminal(format!(
                "'{}' not found in PATH. Install it or add it to your PATH.",
                name
            ))
        })?;
    Ok(())
}

/// Stats file (or FastQC zip) that will be produced for a raw file.
fn output_path_for(raw_file: &RawFile, output_dir: Option<&Path>) -> PathBuf {
    match raw_file {
        RawFile::Bam(p) => make_output_path(p, ".stats", output_dir),
        RawFile::Vcf(p) => make_output_path(p, ".vcf.stats", output_dir),
        RawFile::Fastq(p) => make_output_path(p, "_fastqc.zip", output_dir),
    }
}

/// Reject same-named inputs from different directories that share an output
/// path: the second would be skipped as "already generated" and never checked.
/// Same directory and stem (`x.vcf` + `x.vcf.gz`) counts as one sample.
fn check_output_collisions(raw_files: &[RawFile], output_dir: Option<&Path>) -> Result<()> {
    let mut outputs: HashMap<PathBuf, &Path> = HashMap::new();
    for raw_file in raw_files {
        let (RawFile::Bam(input) | RawFile::Vcf(input) | RawFile::Fastq(input)) = raw_file;
        let output = output_path_for(raw_file, output_dir);
        match outputs.get(&output) {
            Some(first) if first.parent() != input.parent() => {
                return Err(QcForgeError::OutputCollision {
                    first: first.display().to_string(),
                    second: input.display().to_string(),
                    output: output.display().to_string(),
                });
            }
            Some(_) => {}
            None => {
                outputs.insert(output, input);
            }
        }
    }
    Ok(())
}

/// Generate stats files from raw BAM/VCF files
/// Returns paths to newly generated stats files
/// `on_progress` is called with status messages for each file being processed
pub fn generate_stats(
    raw_files: &[RawFile],
    output_dir: Option<&Path>,
    on_progress: impl Fn(&str),
) -> Result<Vec<PathBuf>> {
    check_output_collisions(raw_files, output_dir)?;

    let mut generated = Vec::new();
    let mut need_samtools = false;
    let mut need_bcftools = false;
    let mut need_fastqc = false;

    for f in raw_files {
        match f {
            RawFile::Bam(_) => need_samtools = true,
            RawFile::Vcf(_) => need_bcftools = true,
            RawFile::Fastq(_) => need_fastqc = true,
        }
    }

    if need_samtools {
        check_tool("samtools")?;
    }
    if need_bcftools {
        check_tool("bcftools")?;
    }
    if need_fastqc {
        check_tool("fastqc")?;
    }

    if let Some(dir) = output_dir {
        std::fs::create_dir_all(dir)?;
    }

    for raw_file in raw_files {
        match raw_file {
            RawFile::Bam(bam_path) => {
                let stats_path = output_path_for(raw_file, output_dir);
                if stats_path.exists() {
                    on_progress(&format!("[skip] {}", stats_path.display()));
                    generated.push(stats_path);
                    continue;
                }

                on_progress(&format!(
                    "Running samtools stats on {}",
                    bam_path.file_name().unwrap_or_default().to_string_lossy()
                ));
                let output = Command::new("samtools")
                    .arg("stats")
                    .arg(bam_path)
                    .output()
                    .map_err(|e| QcForgeError::Terminal(format!("samtools stats failed: {}", e)))?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(QcForgeError::Terminal(format!(
                        "samtools stats failed for {}: {}",
                        bam_path.display(),
                        stderr.trim()
                    )));
                }

                std::fs::write(&stats_path, &output.stdout)?;
                generated.push(stats_path);
            }
            RawFile::Vcf(vcf_path) => {
                let stats_path = output_path_for(raw_file, output_dir);
                if stats_path.exists() {
                    on_progress(&format!("[skip] {}", stats_path.display()));
                    generated.push(stats_path);
                    continue;
                }

                on_progress(&format!(
                    "Running bcftools stats on {}",
                    vcf_path.file_name().unwrap_or_default().to_string_lossy()
                ));
                let output = Command::new("bcftools")
                    .arg("stats")
                    .arg(vcf_path)
                    .output()
                    .map_err(|e| QcForgeError::Terminal(format!("bcftools stats failed: {}", e)))?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(QcForgeError::Terminal(format!(
                        "bcftools stats failed for {}: {}",
                        vcf_path.display(),
                        stderr.trim()
                    )));
                }

                std::fs::write(&stats_path, &output.stdout)?;
                generated.push(stats_path);
            }
            RawFile::Fastq(fq_path) => {
                let zip_path = output_path_for(raw_file, output_dir);
                if zip_path.exists() {
                    on_progress(&format!("[skip] {}", zip_path.display()));
                    generated.push(zip_path);
                    continue;
                }

                let out_dir =
                    output_dir.unwrap_or_else(|| fq_path.parent().unwrap_or(Path::new(".")));

                on_progress(&format!(
                    "Running fastqc on {}",
                    fq_path.file_name().unwrap_or_default().to_string_lossy()
                ));
                let output = Command::new("fastqc")
                    .arg(fq_path)
                    .arg("--outdir")
                    .arg(out_dir)
                    .arg("--quiet")
                    .output()
                    .map_err(|e| QcForgeError::Terminal(format!("fastqc failed: {}", e)))?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(QcForgeError::Terminal(format!(
                        "fastqc failed for {}: {}",
                        fq_path.display(),
                        stderr.trim()
                    )));
                }

                generated.push(zip_path);
            }
        }
    }

    Ok(generated)
}

fn make_output_path(input: &Path, suffix: &str, output_dir: Option<&Path>) -> PathBuf {
    let stem = input
        .file_name()
        .map(|f| {
            let name = f.to_string_lossy();
            // Strip known extensions to get a clean stem
            let clean = name
                .strip_suffix(".bam")
                .or_else(|| name.strip_suffix(".vcf.gz"))
                .or_else(|| name.strip_suffix(".vcf"))
                .or_else(|| name.strip_suffix(".bcf"))
                .or_else(|| name.strip_suffix(".fastq.gz"))
                .or_else(|| name.strip_suffix(".fastq"))
                .or_else(|| name.strip_suffix(".fq.gz"))
                .or_else(|| name.strip_suffix(".fq"))
                .unwrap_or(&name);
            clean.to_string()
        })
        .unwrap_or_else(|| "unknown".to_string());

    let dir = output_dir.unwrap_or_else(|| input.parent().unwrap_or(Path::new(".")));
    dir.join(format!("{}{}", stem, suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_creates_missing_output_dir() {
        let root = std::env::temp_dir().join(format!("qcforge_gen_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let out = root.join("nested/stats");

        generate_stats(&[], Some(&out), |_| {}).unwrap();

        let created = out.is_dir();
        let _ = std::fs::remove_dir_all(&root);
        assert!(created);
    }

    #[test]
    fn test_generate_rejects_same_name_from_different_dirs() {
        let raw = [
            RawFile::Bam(PathBuf::from("/data/s1/x.bam")),
            RawFile::Bam(PathBuf::from("/data/s2/x.bam")),
        ];

        let result = check_output_collisions(&raw, Some(Path::new("/out")));

        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("/data/s1/x.bam"), "{}", msg);
        assert!(msg.contains("/data/s2/x.bam"), "{}", msg);
    }

    #[test]
    fn test_no_collision_without_shared_output() {
        let raw = [
            RawFile::Bam(PathBuf::from("/data/s1/x.bam")),
            RawFile::Bam(PathBuf::from("/data/s2/x.bam")),
        ];

        assert!(check_output_collisions(&raw, None).is_ok());
    }

    #[test]
    fn test_no_collision_for_formats_of_one_sample() {
        // x.vcf next to x.vcf.gz is one sample; the second is skipped as before
        let raw = [
            RawFile::Vcf(PathBuf::from("/data/x.vcf")),
            RawFile::Vcf(PathBuf::from("/data/x.vcf.gz")),
        ];

        assert!(check_output_collisions(&raw, Some(Path::new("/out"))).is_ok());
    }
}
