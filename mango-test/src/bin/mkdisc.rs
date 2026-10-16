//! mango-mkdisc: packs our test programs. `dol <elf> <out.dol>` converts an ELF to a DOL;
//! `iso --id ID --name NAME --apploader <elf> --dol <dol> <out.iso>` builds a small disc image
//! with our own apploader. Both outputs are deterministic.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use mango_core::disc::APPLOADER_ADDRESS;
use mango_core::disc::build::{DiscSpec, build_gcm};
use mango_test::mkdisc::{elf_to_dol, elf_to_flat};
use std::path::PathBuf;

#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Dol {
        elf: PathBuf,
        out: PathBuf,
    },
    Iso {
        /// Game code and maker code, six characters.
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
        /// The apploader's date string (YAGCD 13.3: up to ten ASCII characters).
        #[arg(long, default_value = "2026/10/16")]
        date: String,
        #[arg(long)]
        apploader: PathBuf,
        #[arg(long)]
        dol: PathBuf,
        out: PathBuf,
    },
}

fn main() -> Result<()> {
    match Args::parse().cmd {
        Cmd::Dol { elf, out } => {
            let e = std::fs::read(&elf).with_context(|| format!("reading {}", elf.display()))?;
            std::fs::write(&out, elf_to_dol(&e)?)?;
        }
        Cmd::Iso { id, name, date, apploader, dol, out } => {
            let id: [u8; 6] = id.as_bytes().try_into().context("--id must be six characters")?;
            let app = std::fs::read(&apploader).with_context(|| format!("reading {}", apploader.display()))?;
            let (code, entry) = elf_to_flat(&app, APPLOADER_ADDRESS)?;
            let dol = std::fs::read(&dol).with_context(|| format!("reading {}", dol.display()))?;
            let img = build_gcm(&DiscSpec {
                id,
                name: &name,
                apploader_date: &date,
                apploader_code: &code,
                apploader_entry: entry,
                dol: &dol,
                files: &[],
            });
            std::fs::write(&out, img)?;
        }
    }
    Ok(())
}
