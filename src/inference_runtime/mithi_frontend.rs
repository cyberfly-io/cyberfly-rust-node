use super::DbError;
use sentencepiece_rs::SentencePieceProcessor;
use serde::Deserialize;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use unicode_normalization::{char::canonical_combining_class, UnicodeNormalization};

#[derive(Deserialize)]
pub(super) struct Piece {
    pub norm: String,
    pub ids: Vec<i64>,
    pub words: Vec<String>,
    pub owners: Vec<isize>,
    pub groups: usize,
}

pub(super) struct Tokenizer {
    processor: SentencePieceProcessor,
    old2new: Vec<i64>,
}

impl Tokenizer {
    pub fn load(dir: &Path) -> Result<Self, DbError> {
        let processor = SentencePieceProcessor::open(dir.join("spiece.model"))
            .map_err(|e| DbError::InvalidData(e.to_string()))?;
        let bytes = std::fs::read(dir.join("old2new.npy"))?;
        // This release ships a NumPy v1 little-endian, contiguous int64 vector.
        if !bytes.starts_with(b"\x93NUMPY\x01\x00") || bytes.len() < 10 {
            return Err(DbError::InvalidData("Invalid old2new NPY header".into()));
        }
        let start = 10 + usize::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        let header = bytes
            .get(10..start)
            .and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| DbError::InvalidData("Invalid old2new header length".into()))?;
        if !header.contains("'<i8'")
            || !header.contains("(200000,)")
            || bytes.len() - start != 200000 * 8
        {
            return Err(DbError::InvalidData(
                "Unexpected old2new mapping layout".into(),
            ));
        }
        let old2new = bytes[start..]
            .chunks_exact(8)
            .map(|b| i64::from_le_bytes(b.try_into().unwrap()))
            .collect();
        Ok(Self { processor, old2new })
    }

    pub fn meaning_ids(&self, words: &[String]) -> Result<Vec<i64>, DbError> {
        let mut ids = vec![self.old2new[2]];
        for word in words {
            let collapsed = word.split_whitespace().collect::<Vec<_>>().join(" ");
            let normalized = collapsed
                .nfkd()
                .filter(|&c| canonical_combining_class(c) == 0)
                .collect::<String>()
                .to_lowercase();
            for id in self
                .processor
                .encode_to_ids(&normalized)
                .map_err(|e| DbError::InvalidData(e.to_string()))?
            {
                ids.push(*self.old2new.get(id).ok_or_else(|| {
                    DbError::InvalidData("SentencePiece ID outside old2new".into())
                })?);
            }
        }
        ids.push(self.old2new[3]);
        Ok(ids)
    }
}

pub(super) fn phonemes(text: &str, lang: &str) -> Result<Piece, DbError> {
    let python = std::env::var_os("CYBERFLY_MITHI_PYTHON").ok_or_else(|| {
        DbError::ConfigError(
            "Set CYBERFLY_MITHI_PYTHON to the prepared frontend interpreter".into(),
        )
    })?;
    let mut proc = Command::new(python)
        .args(["-I", "-c", include_str!("../../scripts/mithi-phonemes.py")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let input = serde_json::to_vec(&(text, lang))?;
    proc.stdin.take().unwrap().write_all(&input)?;
    let out = proc.wait_with_output()?;
    if !out.status.success() {
        return Err(DbError::InvalidData(format!(
            "Mithi G2P failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    let p: Piece = serde_json::from_slice(&out.stdout)?;
    if p.ids.len() < 3 || p.ids.len() != p.owners.len() {
        return Err(DbError::InvalidData(
            "Empty or misaligned Mithi phoneme sequence".into(),
        ));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the pinned SentencePiece and old2new assets in VERIFIED_MITHI_DIR"]
    fn matches_official_meaning_encoder() {
        let dir = std::env::var("VERIFIED_MITHI_DIR").unwrap();
        let tokenizer = Tokenizer::load(Path::new(&dir)).unwrap();
        let cases: Vec<(Vec<String>, Vec<i64>)> =
            serde_json::from_str(include_str!("../../tests/fixtures/mithi_meaning_ids.json")).unwrap();
        for (words, expected) in cases {
            assert_eq!(tokenizer.meaning_ids(&words).unwrap(), expected, "{words:?}");
        }
    }
}
