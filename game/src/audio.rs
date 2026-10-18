use std::{cmp::Reverse, collections::BTreeMap, sync::Arc};

use bevy::{
    audio::{PlaybackMode, Volume},
    prelude::*,
};

use crate::enemy::EnemyAttackPattern;

const SAMPLE_RATE: u32 = 44_100;
const MAX_PENDING_CUES: usize = 64;
const MAX_SFX_VOICES: usize = 16;

pub(crate) struct GameAudioPlugin;

impl Plugin for GameAudioPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AudioCueQueue>()
            .init_resource::<AudioSettings>()
            .init_resource::<AudioMixer>()
            .add_systems(Startup, initialize_audio_assets)
            .add_systems(
                Update,
                (
                    sync_audio_volumes,
                    update_soundscape,
                    fade_music,
                    play_audio_cues,
                )
                    .chain()
                    .after(crate::sync_audio_soundscape),
            );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AudioCue {
    Center(CenterSound),
    ProtectionBreak,
    Observation(ObservationSound),
    MenuMove,
    MenuConfirm,
    PlayerShot,
    EnemyTelegraph(EnemyAttackPattern),
    EnemyAttack(EnemyAttackPattern),
    Hit,
    EnemyDeath,
    WallImpact,
    PlayerDamaged,
    Infection,
    Sleep,
    RoomClear,
    BossClear,
    BossPhase,
    Descend,
    Extract,
    Defeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ObservationSound {
    Switch,
    Hum,
    Seat,
    Presence,
    Announcement,
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CenterSound {
    Redirect,
    Partition,
    TrainerWarning,
    TrainerPulse,
    Protection,
    Scan,
    Release,
    LinkBreak,
    Network,
    Latch,
    Receipt,
    Vent,
    VistaPane,
    VistaDistance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AudioRequest {
    cue: AudioCue,
    seed: u32,
}

#[derive(Resource, Default)]
pub(crate) struct AudioCueQueue {
    pending: Vec<AudioRequest>,
}

impl AudioCueQueue {
    pub(crate) fn clear_center(&mut self) {
        self.pending
            .retain(|request| !matches!(request.cue, AudioCue::Center(_)));
    }
    pub(crate) fn emit(&mut self, cue: AudioCue, seed: u32) {
        if self.pending.len() < MAX_PENDING_CUES {
            self.pending.push(AudioRequest { cue, seed });
        }
    }
}

#[derive(Resource, Clone, Debug)]
pub(crate) struct AudioSettings {
    pub(crate) muted: bool,
    pub(crate) master_volume: f32,
    pub(crate) effects_volume: f32,
    pub(crate) music_volume: f32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            muted: false,
            master_volume: 0.75,
            effects_volume: 0.8,
            music_volume: 0.35,
        }
    }
}

impl AudioSettings {
    pub(crate) fn status(&self) -> String {
        if self.muted {
            "muted".to_owned()
        } else {
            format!("{}%", (self.master_volume * 100.0).round() as u8)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Soundscape {
    #[default]
    Silent,
    Menu,
    Explore,
    Center,
    Combat,
    Boss,
}

#[derive(Resource, Default)]
pub(crate) struct AudioMixer {
    desired_soundscape: Soundscape,
    active_soundscape: Soundscape,
    cooldowns: BTreeMap<AudioCue, f32>,
}

impl AudioMixer {
    pub(crate) fn set_soundscape(&mut self, soundscape: Soundscape) {
        self.desired_soundscape = soundscape;
    }
}

#[derive(Component, Clone, Copy)]
struct AudioVoice {
    class: VoiceClass,
    bus: AudioBus,
    base_volume: f32,
}

#[derive(Component)]
struct MusicVoice;

#[derive(Component)]
pub(crate) struct CenterVoice;

#[derive(Component)]
struct MusicFade(f32, f32);

#[derive(Component)]
struct CenterLayer(u8);

fn fade_music(
    mut commands: Commands,
    clock: crate::connection_presentation::PresentationClock,
    settings: Res<AudioSettings>,
    mut music: Query<(Entity, &AudioVoice, &mut MusicFade, Option<&mut AudioSink>)>,
) {
    if !clock.advancing() {
        return;
    }
    for (entity, voice, mut fade, sink) in &mut music {
        fade.0 = (fade.0 - clock.time.delta_secs()).max(0.0);
        if let Some(mut sink) = sink {
            sink.set_volume(Volume::Linear(
                effective_volume(&settings, *voice) * (fade.0 / fade.1).clamp(0.0, 1.0),
            ));
        }
        if fade.0 == 0.0 {
            commands.entity(entity).despawn();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VoiceClass {
    Environment,
    Shot,
    Impact,
    Warning,
    Payoff,
    Menu,
}

#[derive(Clone, Copy)]
enum AudioBus {
    Effects,
    Music,
}

#[derive(Resource)]
struct AudioLibrary {
    center_redirect: Handle<AudioSource>,
    center_partition: Handle<AudioSource>,
    center_warning: Handle<AudioSource>,
    center_pulse: Handle<AudioSource>,
    center_protection: Handle<AudioSource>,
    center_scan: Handle<AudioSource>,
    center_release: Handle<AudioSource>,
    center_network: Handle<AudioSource>,
    center_latch: Handle<AudioSource>,
    center_receipt: Handle<AudioSource>,
    center_vent: Handle<AudioSource>,
    vista_pane: Handle<AudioSource>,
    vista_distance: Handle<AudioSource>,
    center_drive: Handle<AudioSource>,
    center_air: Handle<AudioSource>,
    center_link_break: Handle<AudioSource>,
    observation_switch: Handle<AudioSource>,
    observation_hum: Handle<AudioSource>,
    observation_seat: Handle<AudioSource>,
    observation_presence: Handle<AudioSource>,
    observation_announcement: Handle<AudioSource>,
    observation_restore: Handle<AudioSource>,
    player_shot: Handle<AudioSource>,
    enemy_attack: Handle<AudioSource>,
    hit: Handle<AudioSource>,
    death: Handle<AudioSource>,
    wall: Handle<AudioSource>,
    player_damage: Handle<AudioSource>,
    warning_lunge: Handle<AudioSource>,
    warning_shot: Handle<AudioSource>,
    warning_charge: Handle<AudioSource>,
    warning_spread: Handle<AudioSource>,
    infection: Handle<AudioSource>,
    sleep: Handle<AudioSource>,
    room_clear: Handle<AudioSource>,
    boss_clear: Handle<AudioSource>,
    boss_phase: Handle<AudioSource>,
    descend: Handle<AudioSource>,
    extract: Handle<AudioSource>,
    defeat: Handle<AudioSource>,
    menu_move: Handle<AudioSource>,
    menu_confirm: Handle<AudioSource>,
    ambience_menu: Handle<AudioSource>,
    ambience_explore: Handle<AudioSource>,
    ambience_center: Handle<AudioSource>,
    ambience_combat: Handle<AudioSource>,
    ambience_boss: Handle<AudioSource>,
}

fn initialize_audio_assets(mut commands: Commands, mut sources: ResMut<Assets<AudioSource>>) {
    let mut add = |spec| {
        sources.add(AudioSource {
            bytes: Arc::from(synthesize_wav(spec)),
        })
    };
    commands.insert_resource(AudioLibrary {
        center_redirect: add(SynthSpec::chime(480.0, 0.32)),
        center_partition: add(SynthSpec::drop(82.0, 0.24)),
        center_warning: add(SynthSpec::rise(240.0, 0.42)),
        center_pulse: add(SynthSpec::noise(0.12, 0xce01)),
        center_protection: add(SynthSpec::chime(640.0, 0.5)),
        center_scan: add(SynthSpec::pulse(360.0, 0.2)),
        center_release: add(SynthSpec::drop(110.0, 0.35)),
        center_network: add(SynthSpec::rise(95.0, 0.6)),
        center_latch: add(SynthSpec::noise(0.1, 0xce02)),
        center_receipt: add(SynthSpec::pulse(180.0, 0.28)),
        center_vent: add(SynthSpec::drop(65.0, 0.4)),
        vista_pane: add(SynthSpec::drop(140.0, 0.45)),
        vista_distance: add(SynthSpec::pulse(48.0, 0.32)),
        center_drive: add(SynthSpec::ambience(46.0, 0xce03)),
        center_air: add(SynthSpec::ambience(164.0, 0xce04)),
        center_link_break: add(SynthSpec::drop(420.0, 0.16)),
        observation_switch: add(SynthSpec::noise(0.09, 0x0b51)),
        observation_hum: add(SynthSpec::drop(96.0, 1.5)),
        observation_seat: add(SynthSpec::rise(62.0, 0.35)),
        observation_presence: add(SynthSpec::drop(42.0, 0.9)),
        observation_announcement: add(SynthSpec::chime(540.0, 0.48)),
        observation_restore: add(SynthSpec::rise(96.0, 0.6)),
        player_shot: add(SynthSpec::zap(760.0, 0.075)),
        enemy_attack: add(SynthSpec::zap(260.0, 0.11)),
        hit: add(SynthSpec::noise(0.07, 0x17)),
        death: add(SynthSpec::drop(210.0, 0.24)),
        wall: add(SynthSpec::noise(0.045, 0x51)),
        player_damage: add(SynthSpec::drop(135.0, 0.2)),
        warning_lunge: add(SynthSpec::rise(180.0, 0.22)),
        warning_shot: add(SynthSpec::rise(420.0, 0.24)),
        warning_charge: add(SynthSpec::rise(105.0, 0.34)),
        warning_spread: add(SynthSpec::pulse(310.0, 0.34)),
        infection: add(SynthSpec::pulse(92.0, 0.28)),
        sleep: add(SynthSpec::drop(520.0, 0.36)),
        room_clear: add(SynthSpec::chime(430.0, 0.42)),
        boss_clear: add(SynthSpec::chime(250.0, 0.65)),
        boss_phase: add(SynthSpec::pulse(72.0, 0.58)),
        descend: add(SynthSpec::drop(330.0, 0.5)),
        extract: add(SynthSpec::chime(360.0, 0.78)),
        defeat: add(SynthSpec::drop(185.0, 0.8)),
        menu_move: add(SynthSpec::zap(540.0, 0.04)),
        menu_confirm: add(SynthSpec::chime(620.0, 0.12)),
        ambience_menu: add(SynthSpec::ambience(73.0, 0x101)),
        ambience_explore: add(SynthSpec::ambience(92.0, 0x202)),
        ambience_center: add(SynthSpec::ambience(82.0, 0xce00)),
        ambience_combat: add(SynthSpec::ambience(123.0, 0x303)),
        ambience_boss: add(SynthSpec::ambience(55.0, 0x404)),
    });
}

fn sync_audio_volumes(
    settings: Res<AudioSettings>,
    mut sinks: Query<(&AudioVoice, &mut AudioSink)>,
) {
    if !settings.is_changed() {
        return;
    }
    for (voice, mut sink) in &mut sinks {
        sink.set_volume(Volume::Linear(effective_volume(&settings, *voice)));
    }
}

fn update_soundscape(
    mut commands: Commands,
    settings: Res<AudioSettings>,
    library: Option<Res<AudioLibrary>>,
    mut mixer: ResMut<AudioMixer>,
    music: Query<(Entity, Option<&CenterLayer>), With<MusicVoice>>,
) {
    if mixer.desired_soundscape == mixer.active_soundscape {
        return;
    }
    for (entity, layer) in &music {
        if mixer.desired_soundscape == Soundscape::Silent {
            let duration = layer.map_or(0.7, |layer| match layer.0 {
                0 => 2.8,
                1 => 1.6,
                _ => 0.7,
            });
            commands
                .entity(entity)
                .insert(MusicFade(duration, duration));
        } else {
            commands.entity(entity).despawn();
        }
    }
    mixer.active_soundscape = mixer.desired_soundscape;
    let Some(library) = library else {
        return;
    };
    let handle = match mixer.active_soundscape {
        Soundscape::Silent => return,
        Soundscape::Menu => library.ambience_menu.clone(),
        Soundscape::Explore => library.ambience_explore.clone(),
        Soundscape::Center => library.ambience_center.clone(),
        Soundscape::Combat => library.ambience_combat.clone(),
        Soundscape::Boss => library.ambience_boss.clone(),
    };
    let voice = AudioVoice {
        class: VoiceClass::Menu,
        bus: AudioBus::Music,
        base_volume: if mixer.active_soundscape == Soundscape::Center {
            0.55
        } else {
            1.0
        },
    };
    let mut music = commands.spawn((
        AudioPlayer::new(handle),
        PlaybackSettings {
            mode: PlaybackMode::Loop,
            volume: Volume::Linear(effective_volume(&settings, voice)),
            ..default()
        },
        voice,
        MusicVoice,
    ));
    if mixer.active_soundscape == Soundscape::Center {
        music.insert(CenterLayer(0));
        for (index, handle, volume) in [
            (1, library.center_drive.clone(), 0.2),
            (2, library.center_air.clone(), 0.12),
        ] {
            let layer_voice = AudioVoice {
                base_volume: volume,
                ..voice
            };
            commands.spawn((
                MusicVoice,
                CenterLayer(index),
                layer_voice,
                AudioPlayer::new(handle),
                PlaybackSettings {
                    mode: PlaybackMode::Loop,
                    volume: Volume::Linear(effective_volume(&settings, layer_voice)),
                    ..default()
                },
            ));
        }
    }
}

fn play_audio_cues(
    mut commands: Commands,
    time: Res<Time>,
    settings: Res<AudioSettings>,
    library: Option<Res<AudioLibrary>>,
    mut queue: ResMut<AudioCueQueue>,
    mut mixer: ResMut<AudioMixer>,
    voices: Query<&AudioVoice, Without<MusicVoice>>,
) {
    for remaining in mixer.cooldowns.values_mut() {
        *remaining = (*remaining - time.delta_secs()).max(0.0);
    }
    let Some(library) = library else {
        queue.pending.clear();
        return;
    };
    let mut class_counts = voices.iter().fold(BTreeMap::new(), |mut counts, voice| {
        *counts.entry(voice.class).or_insert(0_usize) += 1;
        counts
    });
    let mut active_count = voices.iter().count();
    let mut pending = std::mem::take(&mut queue.pending);
    pending.sort_by_key(|request| Reverse(cue_priority(request.cue)));
    for request in pending {
        let profile = cue_profile(request.cue);
        let class_count = class_counts.get(&profile.class).copied().unwrap_or(0);
        let cooldown = mixer.cooldowns.get(&request.cue).copied().unwrap_or(0.0);
        if !cue_is_admissible(settings.muted, active_count, class_count, cooldown, profile) {
            continue;
        }
        mixer.cooldowns.insert(request.cue, profile.cooldown);
        *class_counts.entry(profile.class).or_insert(0) += 1;
        active_count += 1;
        let speed = deterministic_pitch(request.seed, profile.pitch_variation);
        let voice = AudioVoice {
            class: profile.class,
            bus: AudioBus::Effects,
            base_volume: profile.volume,
        };
        let mut entity = commands.spawn((
            AudioPlayer::new(cue_handle(&library, request.cue)),
            PlaybackSettings {
                mode: PlaybackMode::Despawn,
                volume: Volume::Linear(effective_volume(&settings, voice)),
                speed,
                ..default()
            },
            voice,
        ));
        if matches!(request.cue, AudioCue::Center(_)) {
            entity.insert(CenterVoice);
        }
    }
}

fn cue_is_admissible(
    muted: bool,
    active_count: usize,
    class_count: usize,
    cooldown: f32,
    profile: CueProfile,
) -> bool {
    !muted && active_count < MAX_SFX_VOICES && class_count < profile.voice_limit && cooldown <= 0.0
}

#[derive(Clone, Copy)]
struct CueProfile {
    class: VoiceClass,
    volume: f32,
    cooldown: f32,
    voice_limit: usize,
    pitch_variation: f32,
}

fn cue_profile(cue: AudioCue) -> CueProfile {
    let (class, volume, cooldown, voice_limit, pitch_variation) = match cue {
        AudioCue::Center(CenterSound::VistaPane | CenterSound::VistaDistance) => {
            (VoiceClass::Environment, 0.13, 0.3, 1, 0.0)
        }
        AudioCue::Center(CenterSound::TrainerWarning) => (VoiceClass::Warning, 0.55, 0.1, 2, 0.0),
        AudioCue::Center(CenterSound::Protection | CenterSound::LinkBreak) => {
            (VoiceClass::Payoff, 0.38, 0.1, 2, 0.0)
        }
        AudioCue::Center(_) => (VoiceClass::Environment, 0.25, 0.1, 2, 0.0),
        AudioCue::ProtectionBreak => (VoiceClass::Payoff, 0.5, 0.1, 2, 0.0),
        AudioCue::Observation(_) => (VoiceClass::Environment, 0.24, 0.08, 2, 0.0),
        AudioCue::PlayerShot => (VoiceClass::Shot, 0.34, 0.035, 4, 0.055),
        AudioCue::EnemyAttack(_) => (VoiceClass::Shot, 0.5, 0.055, 4, 0.035),
        AudioCue::Hit => (VoiceClass::Impact, 0.48, 0.025, 4, 0.07),
        AudioCue::WallImpact => (VoiceClass::Impact, 0.25, 0.045, 3, 0.08),
        AudioCue::EnemyTelegraph(_) => (VoiceClass::Warning, 0.58, 0.09, 3, 0.025),
        AudioCue::MenuMove => (VoiceClass::Menu, 0.24, 0.045, 2, 0.02),
        AudioCue::MenuConfirm => (VoiceClass::Menu, 0.36, 0.08, 2, 0.015),
        AudioCue::EnemyDeath => (VoiceClass::Payoff, 0.58, 0.035, 5, 0.06),
        AudioCue::PlayerDamaged => (VoiceClass::Payoff, 0.72, 0.1, 5, 0.025),
        AudioCue::Infection | AudioCue::Sleep => (VoiceClass::Payoff, 0.52, 0.15, 5, 0.03),
        AudioCue::RoomClear => (VoiceClass::Payoff, 0.62, 0.25, 5, 0.0),
        AudioCue::BossClear
        | AudioCue::BossPhase
        | AudioCue::Descend
        | AudioCue::Extract
        | AudioCue::Defeat => (VoiceClass::Payoff, 0.82, 0.35, 5, 0.0),
    };
    CueProfile {
        class,
        volume,
        cooldown,
        voice_limit,
        pitch_variation,
    }
}

fn cue_priority(cue: AudioCue) -> u8 {
    match cue {
        AudioCue::Center(CenterSound::TrainerWarning) => 3,
        AudioCue::Center(CenterSound::Protection | CenterSound::LinkBreak) => 2,
        AudioCue::Center(_) => 0,
        AudioCue::ProtectionBreak => 4,
        AudioCue::Observation(_) => 0,
        AudioCue::Defeat | AudioCue::Extract | AudioCue::BossClear | AudioCue::BossPhase => 5,
        AudioCue::PlayerDamaged | AudioCue::Descend | AudioCue::RoomClear => 4,
        AudioCue::EnemyTelegraph(_) | AudioCue::EnemyDeath | AudioCue::Sleep => 3,
        AudioCue::EnemyAttack(_) | AudioCue::Hit | AudioCue::Infection => 2,
        AudioCue::PlayerShot | AudioCue::WallImpact | AudioCue::MenuConfirm => 1,
        AudioCue::MenuMove => 0,
    }
}

fn cue_handle(library: &AudioLibrary, cue: AudioCue) -> Handle<AudioSource> {
    match cue {
        AudioCue::Center(sound) => match sound {
            CenterSound::Redirect => library.center_redirect.clone(),
            CenterSound::Partition => library.center_partition.clone(),
            CenterSound::TrainerWarning => library.center_warning.clone(),
            CenterSound::TrainerPulse => library.center_pulse.clone(),
            CenterSound::Protection => library.center_protection.clone(),
            CenterSound::Scan => library.center_scan.clone(),
            CenterSound::Release => library.center_release.clone(),
            CenterSound::LinkBreak => library.center_link_break.clone(),
            CenterSound::Network => library.center_network.clone(),
            CenterSound::Latch => library.center_latch.clone(),
            CenterSound::Receipt => library.center_receipt.clone(),
            CenterSound::Vent => library.center_vent.clone(),
            CenterSound::VistaPane => library.vista_pane.clone(),
            CenterSound::VistaDistance => library.vista_distance.clone(),
        },
        AudioCue::ProtectionBreak => library.menu_confirm.clone(),
        AudioCue::Observation(sound) => match sound {
            ObservationSound::Switch => library.observation_switch.clone(),
            ObservationSound::Hum => library.observation_hum.clone(),
            ObservationSound::Seat => library.observation_seat.clone(),
            ObservationSound::Presence => library.observation_presence.clone(),
            ObservationSound::Announcement => library.observation_announcement.clone(),
            ObservationSound::Restore => library.observation_restore.clone(),
        },
        AudioCue::MenuMove => library.menu_move.clone(),
        AudioCue::MenuConfirm => library.menu_confirm.clone(),
        AudioCue::PlayerShot => library.player_shot.clone(),
        AudioCue::EnemyTelegraph(pattern) => match pattern {
            EnemyAttackPattern::Lunge | EnemyAttackPattern::Embrace => {
                library.warning_lunge.clone()
            }
            EnemyAttackPattern::SingleShot => library.warning_shot.clone(),
            EnemyAttackPattern::Charge => library.warning_charge.clone(),
            EnemyAttackPattern::Spread
            | EnemyAttackPattern::TissueSpiral
            | EnemyAttackPattern::BoundarySweep => library.warning_spread.clone(),
        },
        AudioCue::EnemyAttack(_) => library.enemy_attack.clone(),
        AudioCue::Hit => library.hit.clone(),
        AudioCue::EnemyDeath => library.death.clone(),
        AudioCue::WallImpact => library.wall.clone(),
        AudioCue::PlayerDamaged => library.player_damage.clone(),
        AudioCue::Infection => library.infection.clone(),
        AudioCue::Sleep => library.sleep.clone(),
        AudioCue::RoomClear => library.room_clear.clone(),
        AudioCue::BossClear => library.boss_clear.clone(),
        AudioCue::BossPhase => library.boss_phase.clone(),
        AudioCue::Descend => library.descend.clone(),
        AudioCue::Extract => library.extract.clone(),
        AudioCue::Defeat => library.defeat.clone(),
    }
}

fn effective_volume(settings: &AudioSettings, voice: AudioVoice) -> f32 {
    if settings.muted {
        0.0
    } else {
        let bus_volume = match voice.bus {
            AudioBus::Effects => settings.effects_volume,
            AudioBus::Music => settings.music_volume,
        };
        (settings.master_volume * bus_volume * voice.base_volume).clamp(0.0, 1.0)
    }
}

fn deterministic_pitch(seed: u32, variation: f32) -> f32 {
    let mut value = seed ^ 0xa511_e9b3;
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb_352d);
    value ^= value >> 15;
    let unit = value as f32 / u32::MAX as f32;
    1.0 + (unit * 2.0 - 1.0) * variation
}

#[derive(Clone, Copy)]
enum WaveShape {
    Zap,
    Noise,
    Rise,
    Drop,
    Pulse,
    Chime,
    Ambience,
}

#[derive(Clone, Copy)]
struct SynthSpec {
    shape: WaveShape,
    frequency: f32,
    duration: f32,
    seed: u32,
}

impl SynthSpec {
    const fn zap(frequency: f32, duration: f32) -> Self {
        Self::new(WaveShape::Zap, frequency, duration, 1)
    }

    const fn noise(duration: f32, seed: u32) -> Self {
        Self::new(WaveShape::Noise, 180.0, duration, seed)
    }

    const fn rise(frequency: f32, duration: f32) -> Self {
        Self::new(WaveShape::Rise, frequency, duration, 2)
    }

    const fn drop(frequency: f32, duration: f32) -> Self {
        Self::new(WaveShape::Drop, frequency, duration, 3)
    }

    const fn pulse(frequency: f32, duration: f32) -> Self {
        Self::new(WaveShape::Pulse, frequency, duration, 4)
    }

    const fn chime(frequency: f32, duration: f32) -> Self {
        Self::new(WaveShape::Chime, frequency, duration, 5)
    }

    const fn ambience(frequency: f32, seed: u32) -> Self {
        Self::new(WaveShape::Ambience, frequency, 2.0, seed)
    }

    const fn new(shape: WaveShape, frequency: f32, duration: f32, seed: u32) -> Self {
        Self {
            shape,
            frequency,
            duration,
            seed,
        }
    }
}

fn synthesize_wav(spec: SynthSpec) -> Vec<u8> {
    let sample_count = (spec.duration * SAMPLE_RATE as f32).round() as usize;
    let mut pcm = Vec::with_capacity(sample_count);
    let mut phase = 0.0_f32;
    let mut noise = spec.seed.max(1);
    for index in 0..sample_count {
        let progress = index as f32 / sample_count.max(1) as f32;
        let envelope = match spec.shape {
            WaveShape::Ambience => 0.7 + (progress * std::f32::consts::TAU).sin() * 0.08,
            _ => (1.0 - progress).powf(1.8) * (progress * 35.0).min(1.0),
        };
        let frequency = match spec.shape {
            WaveShape::Rise => spec.frequency * (0.65 + progress * 1.1),
            WaveShape::Drop | WaveShape::Zap => spec.frequency * (1.35 - progress * 0.8),
            _ => spec.frequency,
        };
        phase += std::f32::consts::TAU * frequency / SAMPLE_RATE as f32;
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        let noise_sample = (noise as f32 / u32::MAX as f32) * 2.0 - 1.0;
        let sample = match spec.shape {
            WaveShape::Noise => noise_sample,
            WaveShape::Pulse => phase.sin().signum() * 0.55 + (phase * 0.5).sin() * 0.2,
            WaveShape::Chime => phase.sin() * 0.65 + (phase * 2.01).sin() * 0.23,
            WaveShape::Ambience => {
                phase.sin() * 0.32 + (phase * 1.5).sin() * 0.17 + noise_sample * 0.025
            }
            WaveShape::Zap | WaveShape::Rise | WaveShape::Drop => {
                phase.sin() * 0.68 + noise_sample * 0.12
            }
        };
        pcm.push((sample * envelope * 0.55 * f32::from(i16::MAX)) as i16);
    }
    encode_wav(&pcm)
}

fn encode_wav(samples: &[i16]) -> Vec<u8> {
    let data_size = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36_u32.saturating_add(data_size)).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facility_ambience_releases_in_three_bounded_layers() {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(time)
            .init_resource::<AudioSettings>()
            .init_resource::<crate::GameDialogue>()
            .init_resource::<crate::HitStop>()
            .insert_resource(crate::GameScreen::Gameplay)
            .insert_resource(crate::AccessibilitySettings::from_preferences(
                &crate::Preferences::default(),
            ))
            .insert_resource(AudioMixer {
                desired_soundscape: Soundscape::Silent,
                active_soundscape: Soundscape::Center,
                ..default()
            })
            .add_systems(Update, (update_soundscape, fade_music).chain());
        let ids = (0..3)
            .map(|index| {
                app.world_mut()
                    .spawn((
                        MusicVoice,
                        CenterLayer(index),
                        AudioVoice {
                            class: VoiceClass::Menu,
                            bus: AudioBus::Music,
                            base_volume: 0.2,
                        },
                    ))
                    .id()
            })
            .collect::<Vec<_>>();
        for _ in 0..8 {
            app.update();
        }
        assert!(app.world().get_entity(ids[0]).is_ok());
        assert!(app.world().get_entity(ids[1]).is_ok());
        assert!(app.world().get_entity(ids[2]).is_err());
        for _ in 0..10 {
            app.update();
        }
        assert!(app.world().get_entity(ids[0]).is_ok());
        assert!(app.world().get_entity(ids[1]).is_err());
        for _ in 0..12 {
            app.update();
        }
        assert!(ids.iter().all(|id| app.world().get_entity(*id).is_err()));
    }

    #[test]
    fn center_cues_are_bounded_prioritize_warnings_and_clear_on_preview_switch() {
        let warning = AudioCue::Center(CenterSound::TrainerWarning);
        let ambience = AudioCue::Center(CenterSound::Partition);
        assert!(cue_priority(warning) > cue_priority(ambience));
        assert_eq!(cue_profile(warning).class, VoiceClass::Warning);
        let mut queue = AudioCueQueue::default();
        queue.emit(AudioCue::MenuConfirm, 0);
        for seed in 0..200 {
            queue.emit(ambience, seed);
        }
        assert_eq!(queue.pending.len(), MAX_PENDING_CUES);
        queue.clear_center();
        assert_eq!(queue.pending.len(), 1);
        assert_eq!(queue.pending[0].cue, AudioCue::MenuConfirm);
    }

    #[test]
    fn quiet_exit_fades_then_removes_music_even_without_an_audio_device() {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(time)
            .init_resource::<AudioSettings>()
            .init_resource::<crate::GameDialogue>()
            .init_resource::<crate::HitStop>()
            .insert_resource(crate::GameScreen::Gameplay)
            .insert_resource(crate::AccessibilitySettings::from_preferences(
                &crate::Preferences::default(),
            ))
            .insert_resource(AudioMixer {
                desired_soundscape: Soundscape::Silent,
                active_soundscape: Soundscape::Explore,
                ..default()
            })
            .add_systems(Update, (update_soundscape, fade_music).chain());
        let voice = app
            .world_mut()
            .spawn((
                MusicVoice,
                AudioVoice {
                    class: VoiceClass::Menu,
                    bus: AudioBus::Music,
                    base_volume: 1.0,
                },
            ))
            .id();
        app.update();
        assert!(app.world().get::<MusicFade>(voice).is_some());
        let remaining = app.world().get::<MusicFade>(voice).unwrap().0;
        app.insert_resource(crate::GameScreen::Paused);
        for _ in 0..10 {
            app.update();
        }
        assert_eq!(app.world().get::<MusicFade>(voice).unwrap().0, remaining);
        app.insert_resource(crate::GameScreen::Gameplay);
        for _ in 0..10 {
            app.update();
        }
        assert!(app.world().get_entity(voice).is_err());
        assert_eq!(
            app.world().resource::<AudioMixer>().active_soundscape,
            Soundscape::Silent
        );
    }

    #[test]
    fn cue_queue_is_bounded() {
        let mut queue = AudioCueQueue::default();
        for seed in 0..100 {
            queue.emit(AudioCue::PlayerShot, seed);
        }
        assert_eq!(queue.pending.len(), MAX_PENDING_CUES);
    }

    #[test]
    fn pitch_variation_is_deterministic_and_bounded() {
        let first = deterministic_pitch(42, 0.08);
        assert_eq!(first, deterministic_pitch(42, 0.08));
        assert!((0.92..=1.08).contains(&first));
    }

    #[test]
    fn terminal_cues_outrank_rapid_fire_noise() {
        assert!(cue_priority(AudioCue::Defeat) > cue_priority(AudioCue::PlayerShot));
        assert!(cue_priority(AudioCue::BossPhase) > cue_priority(AudioCue::Hit));
    }

    #[test]
    fn voice_and_cooldown_limits_are_hard_caps() {
        let profile = cue_profile(AudioCue::PlayerShot);
        assert!(cue_is_admissible(false, 0, 0, 0.0, profile));
        assert!(!cue_is_admissible(false, MAX_SFX_VOICES, 0, 0.0, profile));
        assert!(!cue_is_admissible(
            false,
            0,
            profile.voice_limit,
            0.0,
            profile
        ));
        assert!(!cue_is_admissible(false, 0, 0, 0.01, profile));
        assert!(!cue_is_admissible(true, 0, 0, 0.0, profile));
    }

    #[test]
    fn generated_audio_is_a_nonempty_pcm_wav() {
        let bytes = synthesize_wav(SynthSpec::zap(440.0, 0.1));
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert!(bytes.len() > 44);
    }

    #[test]
    fn muting_zeroes_both_mixer_buses() {
        let settings = AudioSettings {
            muted: true,
            ..AudioSettings::default()
        };
        let voice = AudioVoice {
            class: VoiceClass::Impact,
            bus: AudioBus::Effects,
            base_volume: 1.0,
        };
        assert_eq!(effective_volume(&settings, voice), 0.0);
        assert_eq!(
            effective_volume(
                &settings,
                AudioVoice {
                    bus: AudioBus::Music,
                    ..voice
                }
            ),
            0.0
        );
    }
}
