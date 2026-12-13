//! API が起動し直しても使えるよう file に残す、再接続の対象と mode と link key。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{error, info};

use crate::bluetooth::{Address, LinkKey};

/// ペアリングで決まった link key と、ペアリングしたこちらのアダプタ。key はそのアダプタでしか使えない。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedKey {
    /// ペアリングしたこちらのアダプタ
    pub adapter_address: Address,
    pub key: LinkKey,
}

/// 次に起動したときの mode。pairing は stopped として残す。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SavedMode {
    Reconnect,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTarget {
    /// 再接続の対象の Switch。対象が無ければ null。field を欠いた file は、対象を消したのか書きかけなのか分からないので
    /// 読めない file とする (deserialize_with を付けた Option は、欠けた field を None にしない)
    #[serde(deserialize_with = "Option::deserialize")]
    pub switch_address: Option<Address>,
    pub mode: SavedMode,
    /// 再接続の対象とのペアリングで決まった link key。受け取っていなければ null
    #[serde(default)]
    pub link_key: Option<PairedKey>,
}

/// 残した file を読めない。
#[derive(Debug, thiserror::Error)]
#[error("cannot read the saved reconnect target {path}: {reason}")]
pub struct UnreadableTargetError {
    path: PathBuf,
    reason: String,
}

/// 再接続の対象と mode と link key を残す file。内容が変わったときだけ書き、書けなかった内容は次に save を呼んだときに
/// 書き直す。link key を含むので、所有者だけが読める mode で書く。
pub struct SavedTargetFile {
    directory: PathBuf,
    path: PathBuf,
    /// file の内容。分からなければ None
    saved: Option<SavedTarget>,
    /// 最後に書けなかった内容。同じ内容で失敗し続ける間、ログを 1 回だけ出す
    unsaved: Option<SavedTarget>,
}

impl SavedTargetFile {
    pub fn new(directory: &Path) -> Self {
        Self {
            directory: directory.to_path_buf(),
            path: directory.join("reconnect-target.json"),
            saved: None,
            unsaved: None,
        }
    }

    /// 残した内容。file が無ければ None。
    ///
    /// # Errors
    ///
    /// file を読めない。message は link key の値を含まない。
    pub fn load(&mut self) -> Result<Option<SavedTarget>, UnreadableTargetError> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(self.unreadable(error.to_string())),
        };
        // serde の誤りの message は file の値を写しうる (key を書き換えた file では link key) ので、場所だけを出す
        let target: SavedTarget = serde_json::from_slice(&bytes).map_err(|error| {
            self.unreadable(format!(
                "the content is not a saved reconnect target (line {}, column {}; the reason is not shown because it \
                 may contain the link key)",
                error.line(),
                error.column()
            ))
        })?;
        self.saved = Some(target.clone());
        Ok(Some(target))
    }

    fn unreadable(&self, reason: String) -> UnreadableTargetError {
        UnreadableTargetError {
            path: self.path.clone(),
            reason,
        }
    }

    /// `target` を、残した内容と違えば書く。書けなくても誤りにしない (書けないまま起動し直すと、前に残した内容に戻る)。
    pub fn save(&mut self, target: &SavedTarget) {
        if self.saved.as_ref() == Some(target) {
            return;
        }
        if let Err(error) = self.replace(target) {
            if self.unsaved.as_ref() != Some(target) {
                error!("cannot save the reconnect target to {}: {error}", self.path.display());
                self.unsaved = Some(target.clone());
            }
            return;
        }
        self.saved = Some(target.clone());
        if self.unsaved.take().is_some() {
            info!("saved the reconnect target to {}", self.path.display());
        }
        // file は置き換わっているので書き直さない。電源が切れると前の内容に戻りうる
        if let Err(error) = File::open(&self.directory).and_then(|directory| directory.sync_all()) {
            error!("cannot sync the directory of {}: {error}", self.path.display());
        }
    }

    /// 書きかけの file を残さないよう、同じ directory に書いてから置き換える。電源が切れても、長さ 0 の file (読めない
    /// file があると API は起動しない) や前の内容が残らないよう、置き換える前に file を fsync する。置き換えは失敗すると
    /// 何も変えないので、失敗した後も file は前の内容のまま。
    fn replace(&self, target: &SavedTarget) -> io::Result<()> {
        let temporary = self.directory.join(".reconnect-target.json.tmp");
        // 前に書きかけた file が残っていても、mode を作り直す
        match fs::remove_file(&temporary) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec(target).expect("the target serializes to JSON"))?;
        file.sync_all()?;
        fs::rename(&temporary, &self.path)
    }
}
