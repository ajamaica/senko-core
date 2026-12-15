//! `libsenko_core`: the one static library Senko links on iOS, and wraps in
//! `libsenko_core_jni.so` on Android. Each engine keeps its own crates and C ABI; this crate
//! only links them into one archive, so the app carries one Rust standard library.
//! To add an engine: a `<name>/{engine,bridge}` pair, a feature below, and a `pub use`.

// GridCraft and WordCraft embed craft-fonts (tens of MB of CJK faces) when this variable is
// set at build time. Senko never ships them, so a build with it set fails here.
const _: () = assert!(option_env!("CRAFT_FONTS_DIR").is_none(), "Unset CRAFT_FONTS_DIR: Senko never embeds craft-fonts.");

/// Sheets (GridCraft): `ss_call`, declared in `include/senko_sheets.h` (module `SenkoSheets`).
#[cfg(feature = "sheets")]
pub use senko_sheets_bridge::ss_call;

/// Docs (WordCraft): `wd_call`, declared in `include/senko_docs.h` (module `SenkoDocs`).
#[cfg(feature = "docs")]
pub use senko_docs_bridge::wd_call;

/// Videos (FilmCraft): `sv_call`, declared in `include/senko_videos.h` (module `SenkoVideos`).
#[cfg(feature = "videos")]
pub use senko_videos::{
    player_audio::{sv_play_audio, sv_play_clear_cache, sv_play_status, sv_play_stop, sv_play_video, sv_play_video_at},
    sv_call,
    transfer::{sv_transfer_cancel, sv_transfer_done, sv_transfer_new, sv_transfer_release, sv_transfer_total, sv_transfer_update},
};

/// Images (PhotoCraft): `si_call`, declared in `include/senko_images.h`.
#[cfg(feature = "images")]
pub use senko_images_bridge::si_call;

/// Presentations (DeckCraft): `sd_call`, declared in `include/senko_decks.h`.
#[cfg(feature = "decks")]
pub use senko_decks_bridge::sd_call;

/// Code (Senko Code editor on forked Lapce core modules): `se_call` and
/// `se_set_credential_provider`, declared in `include/senko_code.h` (module `SenkoCode`).
#[cfg(feature = "code")]
pub use senko_code_bridge::{credentials::se_set_credential_provider, se_call};

/// Experimental shared Linux runtime; production backend selection remains in the apps.
#[cfg(feature = "runtime")]
pub use senko_runtime_bridge::{sr_call, sr_cancel, sr_release};

/// Shared skill archive transport.
#[cfg(feature = "skill-archive")]
pub use senko_skill_archive::bridge::{sa_call, sa_release};

/// Shared model invocation option resolution.
#[cfg(feature = "model-options")]
pub use senko_model_options::bridge::{mo_release, mo_resolve};
