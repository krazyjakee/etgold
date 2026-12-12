//! Culled loud spatial sound pairing (`flashEchoSound` / explosion `*_far` stick sounds) and
//! bounded BSP line-of-sight scheduling into [`DistantAudio`].

use std::borrow::Cow;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;

use super::PlaySoundEvent;
use crate::audio::buses::AudioBus;
use crate::audio::distant::{
    DistantAudio, EXPLOSION_PRIORITY_BOOST, LineOfSight, LocalDistantRequest, LoudSoundCategory,
    category_for_paired_echo, classify_loud_sound, evaluate_distant_sound, is_paired_stock_echo,
    preferred_far_sample, probe_distant_los,
};
use crate::audio::reverb::{EnclosureCache, probe_enclosure};
use crate::audio::scripts::{AudioRng, SoundScripts, has_sound_extension};
use crate::render::MapCollision;
use crate::render::coords::bevy_to_et_pos;

/// Maximum culled loud spatial sounds probed for BSP line-of-sight and queued into
/// [`DistantAudio`] per frame so busy distant firefights stay strictly bounded.
pub(super) const MAX_DISTANT_LOS_PROBES_PER_FRAME: usize = 8;

/// Optional resources used by [`super::handle_play_sound_events`] to route culled loud spatial
/// sounds into [`DistantAudio`] with outdoor/LOS probing and speed-of-sound delay.
#[derive(SystemParam)]
pub struct DistantPlaybackParams<'w> {
    pub(super) time: Option<Res<'w, Time>>,
    pub(super) distant: Option<ResMut<'w, DistantAudio>>,
    pub(super) collision: Option<Res<'w, MapCollision>>,
    pub(super) enclosure_cache: Option<ResMut<'w, EnclosureCache>>,
}

#[derive(Debug)]
pub(super) struct DistantCandidate {
    pub(super) category: LoudSoundCategory,
    pub(super) entity_num: Option<i32>,
    pub(super) source_path: String,
    pub(super) paired_echo_path: Option<String>,
    pub(super) pos_et: glam::Vec3,
    pub(super) distance: f32,
    pub(super) volume: f32,
}

/// Resolves an attenuated `.sounds` script name for distant one-shot classification without
/// touching `rng` for plain file paths. Returns `None` for looping scripts.
fn resolve_distant_oneshot_path<'a>(
    scripts: &'a SoundScripts,
    path: &'a str,
    rng: &mut AudioRng,
) -> Option<&'a str> {
    if !has_sound_extension(path)
        && scripts.get(path).is_some()
        && let Some((script, file)) = scripts.resolve(path, rng.next_u32())
    {
        return (!script.looping).then_some(file);
    }
    Some(path)
}

/// Checks whether `batch[idx + 1]` is the stock `flashEchoSound` or explosion `far` stick-sound
/// paired with a culled primary sound at `batch[idx]`.
fn pair_adjacent_stock_echo<'a>(
    batch: &[&'a PlaySoundEvent],
    idx: usize,
    primary_is_entity: bool,
    primary_path: &str,
    primary_pos_et: glam::Vec3,
    listener_et: glam::Vec3,
) -> Option<&'a str> {
    let PlaySoundEvent::Spatial {
        path: echo_path,
        pos: echo_pos,
        bus: AudioBus::Effects,
        ..
    } = batch.get(idx + 1)?
    else {
        return None;
    };
    if !echo_pos.is_finite() {
        return None;
    }
    let echo_pos_et = bevy_to_et_pos(*echo_pos);
    is_paired_stock_echo(
        primary_is_entity,
        primary_path,
        primary_pos_et,
        echo_path,
        echo_pos_et,
        listener_et,
    )
    .then_some(echo_path.as_str())
}

/// Classifies a culled loud spatial sound (`PlaySoundEvent::Spatial` or `PlaySoundEvent::Entity`),
/// consumes any adjacent paired stock echo, and appends a [`DistantCandidate`] when eligible.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_culled_distant_candidate(
    batch: &[&PlaySoundEvent],
    idx: usize,
    primary_is_entity: bool,
    entity_num: Option<i32>,
    path: &str,
    pos_bevy: Vec3,
    dist: f32,
    volume: f32,
    listener_et: glam::Vec3,
    scripts: &SoundScripts,
    rng: &mut AudioRng,
    consumed_echo: &mut [bool],
    allowed: &mut [bool],
    candidates: &mut Vec<DistantCandidate>,
) {
    let pos_et = bevy_to_et_pos(pos_bevy);
    let paired_echo =
        pair_adjacent_stock_echo(batch, idx, primary_is_entity, path, pos_et, listener_et);
    if paired_echo.is_some() {
        consumed_echo[idx + 1] = true;
        allowed[idx + 1] = false;
    }
    if let Some(resolved) = resolve_distant_oneshot_path(scripts, path, rng) {
        let category = match paired_echo {
            Some(echo) => Some(category_for_paired_echo(resolved, echo)),
            None => classify_loud_sound(resolved, volume),
        };
        if let Some(category) = category {
            candidates.push(DistantCandidate {
                category,
                entity_num,
                source_path: resolved.to_owned(),
                paired_echo_path: paired_echo.map(str::to_owned),
                pos_et,
                distance: dist,
                volume,
            });
        }
    }
}

/// Phase 1b: schedules culled loud sounds into [`DistantAudio`] with bounded BSP LOS probes,
/// preferring paired `flashEchoSound` / stock `*_far.wav` samples over lowpassed source clips.
pub(super) fn schedule_distant_candidates(
    candidates: &mut Vec<DistantCandidate>,
    listener_et: Option<glam::Vec3>,
    distant_ctx: &mut DistantPlaybackParams<'_>,
    rng: &mut AudioRng,
) {
    if candidates.is_empty() {
        return;
    }
    let (Some(l_et), Some(distant)) = (listener_et, distant_ctx.distant.as_deref_mut()) else {
        return;
    };
    let now = distant_ctx
        .time
        .as_deref()
        .map_or(0.0, Time::elapsed_secs_f64);
    candidates.sort_by(|a, b| {
        a.category
            .priority_rank()
            .cmp(&b.category.priority_rank())
            .then_with(|| a.distance.total_cmp(&b.distance))
    });
    let clip = distant_ctx
        .collision
        .as_deref()
        .and_then(|c| c.clip.as_ref());
    let listener_enclosed = match (clip, distant_ctx.enclosure_cache.as_deref_mut()) {
        (Some(clip), Some(cache)) => cache.listener_enclosed(clip, l_et),
        (Some(clip), None) => probe_enclosure(clip, l_et).map_or(0.0, |enc| enc.enclosed),
        _ => 0.0,
    };
    let mut probes_remaining = MAX_DISTANT_LOS_PROBES_PER_FRAME;
    for cand in candidates.drain(..) {
        let dedup_kind = cand.category.dedup_kind();
        if distant.is_duplicate_of_native(dedup_kind, cand.entity_num, cand.pos_et, now)
            || distant.is_on_local_cooldown(dedup_kind, cand.entity_num, cand.pos_et, now)
        {
            continue;
        }
        if probes_remaining == 0 {
            break;
        }
        probes_remaining -= 1;
        let los = match clip {
            Some(clip) => probe_distant_los(clip, l_et, cand.pos_et, listener_enclosed),
            None => LineOfSight::Direct,
        };
        let (path, fallback_path, uses_baked_far) = if let Some(echo) = cand.paired_echo_path {
            (Cow::Owned(echo), Some(Cow::Owned(cand.source_path)), true)
        } else if let Some(stock_far) = preferred_far_sample(&cand.source_path) {
            (
                Cow::Borrowed(stock_far),
                Some(Cow::Owned(cand.source_path)),
                true,
            )
        } else {
            (Cow::Owned(cand.source_path), None, false)
        };
        let Some(eval) = evaluate_distant_sound(
            cand.category,
            cand.distance,
            cand.volume,
            los,
            uses_baked_far,
        ) else {
            continue;
        };
        let priority_boost = match cand.category {
            LoudSoundCategory::Explosion { .. } | LoudSoundCategory::Cannon => {
                EXPLOSION_PRIORITY_BOOST
            }
            LoudSoundCategory::Gunfire
            | LoudSoundCategory::HeavyWeapon
            | LoudSoundCategory::LoudWorld => 0.0,
        };
        distant.schedule_local_oneshot(
            LocalDistantRequest {
                kind: dedup_kind,
                entity_num: cand.entity_num,
                path,
                fallback_path,
                pos_et: cand.pos_et,
                gain: eval.gain,
                cutoff_hz: eval.cutoff_hz,
                delay_secs: eval.delay_secs,
                priority_boost,
            },
            rng,
            now,
        );
    }
}
