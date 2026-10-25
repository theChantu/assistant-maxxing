use bevy::{
    app::AppExit,
    ecs::system::SystemParam,
    math::Rot2,
    prelude::*,
    ui::{UiTransform, Val2},
    window::{PrimaryWindow, WindowResolution},
};
use std::time::{SystemTime, UNIX_EPOCH};

mod audio;
mod automatic_trainer;
mod ballistics;
mod boss_narrative;
mod center_spectacle;
mod character_visual;
mod companion;
mod connection;
mod connection_presentation;
mod connection_progress;
mod connection_scene;
mod cutscene;
mod dialogue;
mod dialogue_fixture;
mod enemy;
mod environment;
mod gratitude;
mod item;
mod item_visual;
mod meeting;
mod narrative;
mod navigation;
mod observation;
mod observation_scene;
mod obstacle_visual;
mod partner;
mod pod;
mod pod_scene;
mod preparation_vista;
mod progression;
mod run;
mod save;
mod settings;
mod support;
mod trainer;
mod trainer_scene;
mod volunteer;
mod volunteer_review;
mod volunteer_scene;
mod world;

use audio::{AudioCue, AudioCueQueue, AudioMixer, AudioSettings, GameAudioPlugin, Soundscape};
use boss_narrative::{
    BossBarkKind, BossBarkQueue, BossBarkRequest, boss_bark_text_with_reflection, reflection_script,
};
use character_visual::{CharacterVisualLibrary, CharacterVisualPlugin, GoonKingArt};
use companion::{
    CompanionChoice, CompanionDisplay, CompanionIntent, CompanionRequest, CompanionRuntime,
};
use cutscene::{CutsceneCompletion, CutsceneDirector, CutsceneId, CutscenePropCue};
use dialogue::{DialogueDirector, DialogueId, DialogueMode, DialogueNodeId};
use dialogue_fixture::{
    bark_id as developer_bark_id, conversation_id as developer_conversation_id,
};
use enemy::{
    EnemyArchetype, EnemyAttackPattern, EnemyAttackPreview, EnemyBrain, EnemyCue, EnemyIntent,
    EnemyObservation, EnemyProjectileRing,
};
use item::{Equipment, ItemKind};
use item_visual::{
    ItemVisualLayer, ItemVisualLibrary, ItemVisualMotion, ItemVisualPlugin, MomsDrawerVisualLayer,
    SpikedDrinkVisualLayer, UsedTamponVisualLayer,
};
use narrative::{
    ExtractionEnding, FloorLandmark, extraction_epilogue, floor_landmarks, landmark_art,
    landmark_dialogue_id,
};
use navigation::{NavigationObstacle, has_line_of_sight, next_navigation_direction};
use pod_scene::{manage_pods, spawn_partner_art, update_partner_art, update_pod_visuals};
use run::{BossReflectionChoice, MAX_REFLECTION_METER, RunPhase, RunSession};
use save::{RunCheckpoint, SaveJournal, SaveRecord};
use settings::{AccessibilitySettings, PreferenceStore, Preferences};
use world::{
    Direction as RoomDirection, DungeonMap, EncounterEnemy, EncounterEnemyKind, GridPosition,
    RoomKind, RoomState, RoomTemplate,
};

const ROOM_HALF_SIZE: Vec2 = Vec2::new(560.0, 300.0);
const PLAYER_SIZE: Vec2 = Vec2::new(30.0, 30.0);
const PROJECTILE_SIZE: Vec2 = Vec2::new(14.0, 6.0);
const ENEMY_PROJECTILE_SIZE: Vec2 = Vec2::new(12.0, 12.0);
const ENEMY_SIZE: Vec2 = Vec2::new(46.0, 46.0);
const BOSS_SIZE: Vec2 = Vec2::new(92.0, 92.0);
const PLAYER_MAX_HEALTH: u8 = 5;
const LUNGER_MAX_HEALTH: u8 = 12;
const COWARD_MAX_HEALTH: u8 = 8;
const BOSS_MAX_HEALTH: u8 = 48;
const PLAYER_START: Vec2 = Vec2::new(-260.0, 0.0);
const ENEMY_PROJECTILE_SPEED: f32 = 500.0;
const SLEEP_DURATION: f32 = 1.25;
const MAP_ORIGIN: Vec2 = Vec2::new(455.0, 235.0);
const MAP_TILE_STEP: f32 = 19.0;
const BARK_DURATION: f32 = 2.5;
const NORMAL_HIT_STOP: f32 = 0.035;
const DEATH_HIT_STOP: f32 = 0.05;
const MAX_HIT_STOP: f32 = 0.06;
const MAX_FEEDBACK_ENTITIES: usize = 200;
const MAX_FEEDBACK_MESSAGES: usize = 64;
const CUTSCENE_BACKDROP_Z: i32 = 70;
const CUTSCENE_TEXT_Z: i32 = 80;
const CUTSCENE_PROP_Z: i32 = 90;
const COMBAT_LAB_SEED: u64 = 0xc0ba_71ab;
const _: () = assert!(CUTSCENE_BACKDROP_Z < CUTSCENE_TEXT_Z);
const _: () = assert!(CUTSCENE_TEXT_Z < CUTSCENE_PROP_Z);

fn main() {
    let preference_store = PreferenceStore::local();
    let (preference_generation, preferences, preference_error) = match preference_store.load() {
        Ok(Some((generation, preferences))) => (generation, preferences, None),
        Ok(None) => (0, Preferences::default(), None),
        Err(error) => (0, Preferences::default(), Some(error.to_string())),
    };
    let audio_settings = AudioSettings {
        muted: preferences.muted,
        master_volume: f32::from(preferences.master_percent) / 100.0,
        effects_volume: f32::from(preferences.effects_percent) / 100.0,
        music_volume: f32::from(preferences.music_percent) / 100.0,
    };
    let accessibility_settings = AccessibilitySettings::from_preferences(&preferences);
    let companion_enabled = preferences.companion_enabled;
    let journal = SaveJournal::local();
    let loaded = journal.load();
    let profile = loaded
        .as_ref()
        .ok()
        .and_then(|save| save.as_ref())
        .map(|save| save.profile.clone())
        .unwrap_or_default();
    let (
        run,
        equipment,
        player_health,
        player_position,
        generation,
        has_continue,
        last_seed,
        save_error,
    ) = match loaded {
        Ok(Some(loaded)) => match loaded.record {
            SaveRecord::Active(checkpoint) => {
                let seed = checkpoint.run.root_seed;
                (
                    checkpoint.run,
                    checkpoint.equipment,
                    checkpoint.player_health,
                    Vec2::new(
                        f32::from(checkpoint.player_position[0]),
                        f32::from(checkpoint.player_position[1]),
                    ),
                    loaded.generation,
                    true,
                    Some(seed),
                    None,
                )
            }
            SaveRecord::Inactive { last_seed } => (
                RunSession::new(fresh_seed(), None),
                Equipment::default(),
                PLAYER_MAX_HEALTH,
                PLAYER_START,
                loaded.generation,
                false,
                Some(last_seed),
                None,
            ),
        },
        Ok(None) => (
            RunSession::new(fresh_seed(), None),
            Equipment::default(),
            PLAYER_MAX_HEALTH,
            PLAYER_START,
            0,
            false,
            None,
            None,
        ),
        Err(error) => (
            RunSession::new(fresh_seed(), None),
            Equipment::default(),
            PLAYER_MAX_HEALTH,
            PLAYER_START,
            0,
            false,
            None,
            Some(error.to_string()),
        ),
    };
    let item_prompt_visible = run.map.current().cleared && run.map.current().item_reward.is_some();
    App::new()
        .insert_resource(ClearColor(Color::srgb(0.035, 0.04, 0.055)))
        .init_resource::<FeelTuning>()
        .insert_resource(CombatRound {
            item_prompt_visible,
        })
        .init_resource::<CameraShake>()
        .init_resource::<HitStop>()
        .init_resource::<CombatFeedbackQueue>()
        .init_resource::<BossBarkQueue>()
        .init_resource::<RoomClearCelebration>()
        .insert_resource(audio_settings)
        .insert_resource(accessibility_settings)
        .insert_resource(CompanionRuntime::new(companion_enabled))
        .insert_resource(PreferenceRuntime {
            store: preference_store,
            generation: preference_generation,
            error: preference_error,
            last_attempted: preferences,
        })
        .init_resource::<DeveloperHud>()
        .init_resource::<UiTransition>()
        .init_resource::<CutsceneDirector>()
        .insert_resource(CombatLab {
            launch_connection: std::env::args()
                .find_map(|argument| CombatLabEncounter::connection_launch_argument(&argument)),
            launch_observation: std::env::args()
                .any(|argument| argument == "--observation-preview"),
            ..default()
        })
        .init_resource::<gratitude::GratitudeClock>()
        .init_resource::<trainer::Trainer>()
        .init_resource::<observation::Observation>()
        .init_resource::<connection::ConnectionRuntime>()
        .init_resource::<volunteer::ConveyorClock>()
        .insert_resource(volunteer::Preview::from_args())
        .insert_resource(volunteer_scene::Showcase::from_args())
        .insert_resource(volunteer_review::Review::from_args())
        .insert_resource(center_spectacle::ShowcaseConfig::from_args())
        .insert_resource(meeting::MeetingPreview::from_args())
        .insert_resource(PlayerItems {
            equipment,
            inspect_open: false,
        })
        .insert_resource(RunWorld(run))
        .insert_resource(InitialPlayerHealth(player_health))
        .insert_resource(InitialPlayerPosition(player_position))
        .insert_resource(GameScreen::Title)
        .insert_resource(RunMenu::new(has_continue))
        .insert_resource(SaveRuntime {
            profile,
            journal,
            generation,
            has_continue,
            last_seed,
            error: save_error,
        })
        .init_resource::<CheckpointRequest>()
        .init_resource::<AiDebug>()
        .init_resource::<GameDialogue>()
        .insert_resource(Time::<Fixed>::from_hz(60.0))
        .add_plugins(
            DefaultPlugins
                .set(ImagePlugin::default_nearest())
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Assistant Maxxing — Feel Sandbox".to_owned(),
                        resolution: WindowResolution::new(1280, 720),
                        resizable: false,
                        ..default()
                    }),
                    ..default()
                }),
        )
        .add_plugins(CharacterVisualPlugin)
        .add_plugins(ItemVisualPlugin)
        .add_plugins(GameAudioPlugin)
        .add_systems(Startup, preparation_vista::initialize_vista)
        .add_systems(
            Startup,
            setup
                .after(item_visual::initialize_item_visuals)
                .after(character_visual::initialize_character_visuals),
        )
        .add_systems(
            Update,
            (
                poll_companion,
                volunteer_review::drive,
                update_run_menu,
                volunteer::initialize_preview,
                update_cutscene,
                update_dialogue,
            )
                .chain(),
        )
        .add_systems(
            Update,
            (
                toggle_developer_hud,
                tune_feel,
                track_floor_time.run_if(meeting_inactive),
                manage_pods,
                connection::update_connection,
                meeting::update_meeting.run_if(combat_not_stopped),
                trainer::request_activation,
                manage_items.run_if(meeting_inactive),
                aim_player.run_if(meeting_inactive),
            )
                .chain()
                .run_if(dialogue_not_modal)
                .run_if(gameplay_simulation_active)
                .after(update_dialogue),
        )
        .add_systems(
            Update,
            (
                move_player,
                fire_projectiles,
                move_projectiles,
                move_enemy_projectiles,
                resolve_projectile_hits,
                damage_player,
                volunteer::tick_assignments,
                cleanup_terminal_combat,
                transition_rooms,
                trigger_landmark_observations,
            )
                .chain()
                .run_if(dialogue_not_modal)
                .run_if(gameplay_simulation_active)
                .run_if(combat_not_stopped)
                .run_if(meeting_inactive)
                .after(aim_player),
        )
        .add_systems(
            Update,
            (
                (
                    update_hit_stop,
                    spawn_combat_feedback,
                    observation::update_observation,
                )
                    .chain(),
                animate_combat_feedback,
                update_attack_visuals,
                update_combat_feedback,
                update_boss_visuals,
                (
                    queue_boss_entrance_barks,
                    spawn_boss_barks,
                    update_boss_barks,
                )
                    .chain(),
                update_camera_shake,
                toggle_item_shader_preview,
                (
                    update_room_visuals,
                    update_pod_visuals,
                    update_partner_art,
                    environment::update_environment,
                    (
                        volunteer_scene::update_factory,
                        volunteer::render_chapter,
                        volunteer_scene::animate_factory,
                    )
                        .chain(),
                    volunteer::cleanup_assignments,
                    environment::update_support_art,
                    environment::update_dispenser_mechanism,
                    trainer_scene::render_trainer,
                    observation_scene::render_observation,
                    connection_scene::render_connection,
                    connection_presentation::update_presentation,
                    connection_presentation::render_decor,
                    center_spectacle::render_spectacle,
                    preparation_vista::render_vista,
                    meeting::render_meeting,
                    meeting::render_seating,
                    automatic_trainer::render_automatic_trainer,
                )
                    .chain(),
                update_hud,
                volunteer::position_preview_hud,
                render_ai_debug,
                update_readout,
                update_sleep_readout,
                (render_cutscene, update_completion_readout).chain(),
                update_dialogue_readout,
                persist_requested_checkpoint,
                persist_preferences,
                sync_audio_soundscape,
                update_ui_transition,
            )
                .chain()
                .after(transition_rooms),
        )
        .add_systems(
            FixedUpdate,
            (
                tick_item_state,
                gratitude::tick_gratitude,
                trainer::tick_trainer,
                automatic_trainer::tick_automatic_trainer,
                update_enemy,
                volunteer::tick_conveyors,
                support::update_support,
            )
                .chain()
                .run_if(dialogue_not_modal)
                .run_if(gameplay_simulation_active)
                .run_if(combat_not_stopped)
                .run_if(meeting_inactive),
        )
        .run();
}

#[derive(Resource, Clone, Debug)]
struct FeelTuning {
    player_speed: f32,
    dash_multiplier: f32,
    dash_duration: f32,
    dash_cooldown: f32,
    projectile_speed: f32,
    shots_per_second: f32,
}

impl Default for FeelTuning {
    fn default() -> Self {
        Self {
            player_speed: 260.0,
            dash_multiplier: 3.0,
            dash_duration: 0.14,
            dash_cooldown: 0.65,
            projectile_speed: 720.0,
            shots_per_second: 4.0,
        }
    }
}

impl FeelTuning {
    fn adjust_speed(&mut self, amount: f32) {
        self.player_speed = (self.player_speed + amount).clamp(100.0, 600.0);
    }

    fn adjust_dash(&mut self, amount: f32) {
        self.dash_multiplier = (self.dash_multiplier + amount).clamp(1.0, 8.0);
    }

    fn adjust_projectile_speed(&mut self, amount: f32) {
        self.projectile_speed = (self.projectile_speed + amount).clamp(200.0, 1_600.0);
    }
}

#[derive(Resource, Clone, Copy, Default)]
struct CombatRound {
    item_prompt_visible: bool,
}

#[derive(Resource, Clone, Default)]
struct PlayerItems {
    equipment: Equipment,
    inspect_open: bool,
}

#[derive(Resource)]
struct RunWorld(RunSession);

impl Default for RunWorld {
    fn default() -> Self {
        Self(RunSession::new(1, None))
    }
}

#[derive(Resource)]
struct InitialPlayerHealth(u8);

#[derive(Resource)]
struct InitialPlayerPosition(Vec2);

#[derive(Resource, Clone, Copy, Debug, PartialEq, Eq)]
enum GameScreen {
    Title,
    Cutscene,
    Gameplay,
    Paused,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleChoice {
    Continue,
    NewRun,
    RetrySeed,
    Settings,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsReturn {
    Title,
    Paused,
}

#[derive(Resource)]
struct RunMenu {
    catalog_open: bool,
    title_selection: usize,
    pause_selection: usize,
    extraction_selection: usize,
    reflection_selection: usize,
    terminal_selection: usize,
    settings_selection: usize,
    settings_return: SettingsReturn,
    cutscene_preview_index: usize,
    input_lock_remaining: f32,
}

impl RunMenu {
    const fn new(has_continue: bool) -> Self {
        Self {
            catalog_open: false,
            title_selection: if has_continue { 0 } else { 1 },
            pause_selection: 0,
            extraction_selection: 0,
            reflection_selection: 0,
            terminal_selection: 0,
            settings_selection: 0,
            settings_return: SettingsReturn::Title,
            cutscene_preview_index: 0,
            input_lock_remaining: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CombatLabEncounter {
    LungerPack,
    RangedPressure,
    DinkTank,
    GoonKing,
    FulfillmentPod,
    AccountabilityPartner,
    EmptyWallet,
    FullWallet,
    RecoveryPod,
    GratitudeExercise,
    SupportedAvoidance,
    AdvancedGratitude,
    TrainerTarget,
    TrainerLunger,
    TrainerSupport,
    EnvironmentLobby,
    EnvironmentCourt,
    EnvironmentPillars,
    EnvironmentTrainer,
    EnvironmentBooths,
    EnvironmentBoss,
    EnvironmentRespite,
    EnvironmentPod,
    ObservationPreview,
    ObservationCombat,
    ConnectionFull,
    ConnectionPreparation,
    ConnectionGate,
    AutomaticTarget,
    AutomaticFight,
    ConnectionDetour,
    ConnectionProtection,
    ConnectionSupport,
    ConnectionReward,
    ConnectionApproach,
    ConnectionMeeting,
    Volunteer(volunteer::Room),
}

impl CombatLabEncounter {
    fn connection_launch_argument(argument: &str) -> Option<Self> {
        if let Some(role) = volunteer::preview_role(argument) {
            return Some(Self::Volunteer(role));
        }
        if let Some(beat) = center_spectacle::Showcase::parse(argument) {
            return Some(beat.fixture());
        }
        Some(match argument {
            "--connection-preview" | "--connection-preview=full" => Self::ConnectionFull,
            "--connection-preview=target" => Self::AutomaticTarget,
            "--connection-preview=trainer" => Self::AutomaticFight,
            "--connection-preview=route" => Self::ConnectionPreparation,
            "--connection-preview=detour" => Self::ConnectionDetour,
            "--connection-preview=protection" => Self::ConnectionProtection,
            "--connection-preview=support" => Self::ConnectionSupport,
            "--connection-preview=gate" => Self::ConnectionGate,
            "--connection-preview=reward" => Self::ConnectionReward,
            "--connection-preview=approach" => Self::ConnectionApproach,
            "--meeting-preview"
            | "--meeting-preview=conversation"
            | "--meeting-preview=sitting"
            | "--meeting-preview=hold"
            | "--meeting-preview=handoff"
            | "--meeting-preview=reduced" => Self::ConnectionMeeting,
            "--meeting-preview=approach" => Self::ConnectionApproach,
            _ => return None,
        })
    }
    const ALL: [Self; 46] = [
        Self::LungerPack,
        Self::RangedPressure,
        Self::DinkTank,
        Self::GoonKing,
        Self::FulfillmentPod,
        Self::AccountabilityPartner,
        Self::EmptyWallet,
        Self::FullWallet,
        Self::RecoveryPod,
        Self::GratitudeExercise,
        Self::SupportedAvoidance,
        Self::AdvancedGratitude,
        Self::TrainerTarget,
        Self::TrainerLunger,
        Self::TrainerSupport,
        Self::EnvironmentLobby,
        Self::EnvironmentCourt,
        Self::EnvironmentPillars,
        Self::EnvironmentTrainer,
        Self::EnvironmentBooths,
        Self::EnvironmentBoss,
        Self::EnvironmentRespite,
        Self::EnvironmentPod,
        Self::ObservationPreview,
        Self::ObservationCombat,
        Self::ConnectionFull,
        Self::AutomaticTarget,
        Self::AutomaticFight,
        Self::ConnectionPreparation,
        Self::ConnectionDetour,
        Self::ConnectionProtection,
        Self::ConnectionSupport,
        Self::ConnectionGate,
        Self::ConnectionReward,
        Self::ConnectionApproach,
        Self::ConnectionMeeting,
        Self::Volunteer(volunteer::Room::Arrival),
        Self::Volunteer(volunteer::Room::Cart),
        Self::Volunteer(volunteer::Room::Coordinator),
        Self::Volunteer(volunteer::Room::Belts),
        Self::Volunteer(volunteer::Room::CartBelts),
        Self::Volunteer(volunteer::Room::Dispatch),
        Self::Volunteer(volunteer::Room::Combined),
        Self::Volunteer(volunteer::Room::Respite),
        Self::Volunteer(volunteer::Room::Boss),
        Self::Volunteer(volunteer::Room::Donations),
    ];

    const fn at(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Volunteer(_) => "VOLUNTEER CHAPTER [WORKING ROLES]",
            Self::LungerPack => "LUNGER PACK",
            Self::RangedPressure => "RANGED PRESSURE",
            Self::DinkTank => "THE DINK TANK",
            Self::GoonKing => "THE GOON KING",
            Self::FulfillmentPod => "FULFILLMENT POD",
            Self::AccountabilityPartner => "ACCOUNTABILITY PARTNER",
            Self::EmptyWallet => "POD · EMPTY WALLET",
            Self::FullWallet => "POD · FULL WALLET",
            Self::RecoveryPod => "POD · RECOVERY OFFER",
            Self::GratitudeExercise => "COMPULSORY GRATITUDE",
            Self::SupportedAvoidance => "SUPPORTED AVOIDANCE",
            Self::AdvancedGratitude => "ADVANCED GRATITUDE",
            Self::TrainerTarget => "PERSONAL SPACE · TARGET (R RESET)",
            Self::TrainerLunger => "PERSONAL SPACE · LUNGER",
            Self::TrainerSupport => "PERSONAL SPACE · SUPPORTED",
            Self::EnvironmentLobby => "ENVIRONMENT · LOBBY",
            Self::EnvironmentCourt => "ENVIRONMENT · PRACTICE COURT",
            Self::EnvironmentPillars => "ENVIRONMENT · CONFIDENCE MONUMENTS",
            Self::EnvironmentTrainer => "ENVIRONMENT · SOLO TRAINER",
            Self::EnvironmentBooths => "ENVIRONMENT · CONNECTION BOOTHS",
            Self::EnvironmentBoss => "ENVIRONMENT · PRIVATE ARENA",
            Self::EnvironmentRespite => "ENVIRONMENT · TRACKED REST",
            Self::EnvironmentPod => "ENVIRONMENT · FULFILLMENT SERVICES",
            Self::ObservationPreview => "OBSERVATION COURT · SCENE",
            Self::ObservationCombat => "OBSERVATION COURT · COMBAT",
            Self::ConnectionFull => "CONNECTION CENTER · FULL CIRCUIT",
            Self::ConnectionPreparation => "CONNECTION CENTER · ROUTE CHOICE",
            Self::ConnectionGate => "CONNECTION CENTER · READINESS GATE",
            Self::AutomaticTarget => "AUTOMATIC TRAINER · STATIONARY TARGET",
            Self::AutomaticFight => "AUTOMATIC TRAINER · LUNGER",
            Self::ConnectionDetour => "CONNECTION CENTER · OPTIONAL DETOUR",
            Self::ConnectionProtection => "CONNECTION CENTER · PROTECTION",
            Self::ConnectionSupport => "CONNECTION CENTER · SUPPORTED AVOIDANCE",
            Self::ConnectionReward => "CONNECTION CENTER · PROTECTION CEREMONY (N REPLAY)",
            Self::ConnectionApproach => "CONNECTION CENTER · QUIET APPROACH (N REPLAY)",
            Self::ConnectionMeeting => "MEETING PLACEHOLDER · ENTER ADVANCE / BACKSPACE SKIP",
        }
    }

    fn room(self) -> RoomState {
        if let Self::Volunteer(role) = self {
            return volunteer::room_state(role, 0, 2);
        }
        if let Some((kind, template)) = self.environment_template() {
            return RoomState {
                volunteer: None,
                observation: self == Self::ObservationPreview,
                trainer: None,
                kind,
                template,
                visited: true,
                cleared: true,
                item_reward: None,
                respite_available: false,
                token_drop: false,
                gratitude: false,
                encounter: Vec::new(),
                pod: (kind == RoomKind::Reward)
                    .then(|| pod::FulfillmentPod::new(ItemKind::SpikedDrink, false)),
            };
        }
        if matches!(
            self,
            Self::FulfillmentPod
                | Self::AccountabilityPartner
                | Self::EmptyWallet
                | Self::FullWallet
                | Self::RecoveryPod
        ) {
            return RoomState {
                volunteer: None,
                observation: false,
                trainer: None,
                gratitude: false,
                kind: RoomKind::Reward,
                template: RoomTemplate::Open,
                visited: true,
                cleared: true,
                item_reward: None,
                respite_available: false,
                token_drop: false,
                encounter: Vec::new(),
                pod: Some(pod::FulfillmentPod::new(
                    ItemKind::SpikedDrink,
                    self == Self::AccountabilityPartner,
                )),
            };
        }
        let (kind, template, enemies) = match self {
            Self::ObservationCombat => (
                RoomKind::Combat,
                RoomTemplate::Open,
                vec![EncounterEnemyKind::Lunger],
            ),
            Self::ObservationPreview
            | Self::ConnectionFull
            | Self::ConnectionPreparation
            | Self::AutomaticTarget
            | Self::AutomaticFight
            | Self::ConnectionDetour
            | Self::ConnectionProtection
            | Self::ConnectionSupport
            | Self::ConnectionReward
            | Self::ConnectionApproach
            | Self::ConnectionMeeting
            | Self::ConnectionGate
            | Self::Volunteer(_) => unreachable!("scene preview handled above"),
            Self::TrainerTarget | Self::TrainerLunger => (
                RoomKind::Combat,
                RoomTemplate::CenterBlock,
                vec![EncounterEnemyKind::Lunger],
            ),
            Self::TrainerSupport => (
                RoomKind::Combat,
                RoomTemplate::CenterBlock,
                vec![
                    EncounterEnemyKind::Lunger,
                    EncounterEnemyKind::AffirmationDispenser,
                ],
            ),
            Self::GratitudeExercise => (
                RoomKind::Combat,
                RoomTemplate::Open,
                vec![EncounterEnemyKind::Lunger],
            ),
            Self::SupportedAvoidance => (
                RoomKind::Combat,
                RoomTemplate::TwinPillars,
                vec![
                    EncounterEnemyKind::Lunger,
                    EncounterEnemyKind::AffirmationDispenser,
                ],
            ),
            Self::AdvancedGratitude => (
                RoomKind::Combat,
                RoomTemplate::CenterBlock,
                vec![
                    EncounterEnemyKind::Lunger,
                    EncounterEnemyKind::AffirmationDispenser,
                ],
            ),
            Self::EnvironmentLobby
            | Self::EnvironmentCourt
            | Self::EnvironmentPillars
            | Self::EnvironmentTrainer
            | Self::EnvironmentBooths
            | Self::EnvironmentBoss
            | Self::EnvironmentRespite
            | Self::EnvironmentPod => unreachable!("environment handled above"),
            Self::FulfillmentPod
            | Self::AccountabilityPartner
            | Self::EmptyWallet
            | Self::FullWallet
            | Self::RecoveryPod => unreachable!("pod preview handled above"),
            Self::LungerPack => (
                RoomKind::Combat,
                RoomTemplate::TwinPillars,
                vec![
                    EncounterEnemyKind::Lunger,
                    EncounterEnemyKind::Lunger,
                    EncounterEnemyKind::Lunger,
                ],
            ),
            Self::RangedPressure => (
                RoomKind::Combat,
                RoomTemplate::SplitLane,
                vec![EncounterEnemyKind::Lunger, EncounterEnemyKind::RangedCoward],
            ),
            Self::DinkTank => (
                RoomKind::Boss,
                RoomTemplate::BossArena,
                vec![EncounterEnemyKind::DinkTank],
            ),
            Self::GoonKing => (
                RoomKind::Boss,
                RoomTemplate::BossArena,
                vec![EncounterEnemyKind::GoonKing],
            ),
        };
        RoomState {
            volunteer: None,
            observation: self == Self::ObservationCombat,
            trainer: matches!(
                self,
                Self::TrainerTarget | Self::TrainerLunger | Self::TrainerSupport
            )
            .then_some(trainer::TrainerPlacement::East),
            gratitude: matches!(self, Self::GratitudeExercise | Self::AdvancedGratitude),
            pod: None,
            token_drop: false,
            kind,
            template,
            visited: true,
            cleared: false,
            item_reward: None,
            respite_available: false,
            encounter: enemies
                .into_iter()
                .map(|kind| EncounterEnemy {
                    kind,
                    health_bonus: 0,
                    defeated: false,
                })
                .collect(),
        }
    }

    fn environment_template(self) -> Option<(RoomKind, RoomTemplate)> {
        Some(match self {
            Self::ConnectionFull
            | Self::ConnectionPreparation
            | Self::ConnectionGate
            | Self::AutomaticTarget
            | Self::AutomaticFight
            | Self::ConnectionDetour
            | Self::ConnectionProtection
            | Self::ConnectionSupport
            | Self::ConnectionReward
            | Self::ConnectionApproach
            | Self::ConnectionMeeting => (RoomKind::Combat, RoomTemplate::Open),
            Self::ObservationPreview => (RoomKind::Combat, RoomTemplate::Open),
            Self::EnvironmentLobby => (RoomKind::Start, RoomTemplate::Open),
            Self::EnvironmentCourt => (RoomKind::Combat, RoomTemplate::Open),
            Self::EnvironmentPillars => (RoomKind::Combat, RoomTemplate::TwinPillars),
            Self::EnvironmentTrainer => (RoomKind::Combat, RoomTemplate::CenterBlock),
            Self::EnvironmentBooths => (RoomKind::Combat, RoomTemplate::SplitLane),
            Self::EnvironmentBoss => (RoomKind::Boss, RoomTemplate::BossArena),
            Self::EnvironmentRespite => (RoomKind::Respite, RoomTemplate::Open),
            Self::EnvironmentPod => (RoomKind::Reward, RoomTemplate::Open),
            _ => return None,
        })
    }
}

struct CombatLabSnapshot {
    conveyor: volunteer::ConveyorClock,
    connection: connection::ConnectionRuntime,
    observation: observation::Observation,
    trainer: trainer::Trainer,
    gratitude: gratitude::GratitudeClock,
    run: RunSession,
    items: PlayerItems,
    round: CombatRound,
    player: Player,
    transform: Transform,
    checkpoint: CheckpointRequest,
}

#[derive(Resource, Default)]
struct CombatLab {
    launch_connection: Option<CombatLabEncounter>,
    launch_observation: bool,
    next_encounter: usize,
    current: Option<CombatLabEncounter>,
    snapshot: Option<CombatLabSnapshot>,
}

impl CombatLab {
    const fn is_active(&self) -> bool {
        self.snapshot.is_some()
    }

    fn take_next(&mut self) -> CombatLabEncounter {
        let encounter = CombatLabEncounter::at(self.next_encounter);
        self.next_encounter = (self.next_encounter + 1) % CombatLabEncounter::ALL.len();
        self.current = Some(encounter);
        encounter
    }
}

#[derive(Resource)]
struct SaveRuntime {
    profile: progression::Profile,
    journal: SaveJournal,
    generation: u64,
    has_continue: bool,
    last_seed: Option<u64>,
    error: Option<String>,
}

#[derive(Resource)]
struct PreferenceRuntime {
    store: PreferenceStore,
    generation: u64,
    error: Option<String>,
    last_attempted: Preferences,
}

#[derive(Resource, Default)]
struct DeveloperHud {
    visible: bool,
}

#[derive(Resource)]
struct UiTransition {
    previous_screen: GameScreen,
    previous_phase: RunPhase,
    previous_floor: u32,
    previous_room: GridPosition,
    remaining: f32,
}

impl Default for UiTransition {
    fn default() -> Self {
        Self {
            previous_screen: GameScreen::Title,
            previous_phase: RunPhase::Playing,
            previous_floor: 1,
            previous_room: GridPosition::default(),
            remaining: 0.0,
        }
    }
}

#[derive(Resource, Clone, Default)]
struct CheckpointRequest {
    active: bool,
    tombstone_seed: Option<u64>,
}

impl CheckpointRequest {
    fn active(&mut self) {
        if self.tombstone_seed.is_none() {
            self.active = true;
        }
    }

    fn tombstone(&mut self, seed: u64) {
        self.active = false;
        self.tombstone_seed = Some(seed);
    }
}

impl std::ops::Deref for RunWorld {
    type Target = RunSession;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for RunWorld {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[derive(Resource, Default)]
struct CameraShake {
    remaining: f32,
    intensity: f32,
    phase: f32,
}

#[derive(Resource, Default)]
struct HitStop {
    remaining: f32,
}

impl HitStop {
    fn request(&mut self, duration: f32) {
        self.remaining = self.remaining.max(duration).clamp(0.0, MAX_HIT_STOP);
    }
}

#[derive(Resource, Default)]
struct RoomClearCelebration {
    remaining: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeedbackPalette {
    Approval,
    Player,
    Lunger,
    Coward,
    Boss,
    Infection,
    Sleep,
    RoomClear,
    Wall,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CombatFeedbackKind {
    ProtectionBreak,
    Impact,
    EnemyDeath,
    PlayerDamaged,
    Defeat,
    RoomCleared { boss: bool },
    Infection,
    Sleep,
    WallImpact,
    WallSlam,
    EnemyAttack { pattern: EnemyAttackPattern },
    BossPhaseTransition,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CombatFeedback {
    kind: CombatFeedbackKind,
    position: Vec2,
    direction: Vec2,
    palette: FeedbackPalette,
    seed: u32,
}

#[derive(Resource, Default)]
struct CombatFeedbackQueue {
    pending: Vec<CombatFeedback>,
}

impl CombatFeedbackQueue {
    fn push(&mut self, feedback: CombatFeedback) {
        if self.pending.len() < MAX_FEEDBACK_MESSAGES {
            self.pending.push(feedback);
        }
    }
}

#[derive(Resource, Default)]
struct AiDebug {
    enabled: bool,
}

#[derive(Resource)]
struct GameDialogue {
    director: DialogueDirector,
    bark_remaining: f32,
    displayed_node: Option<(DialogueId, DialogueNodeId)>,
}

impl Default for GameDialogue {
    fn default() -> Self {
        let mut definitions = dialogue_fixture::definitions()
            .into_iter()
            .collect::<Vec<_>>();
        definitions.extend(narrative::dialogue_definitions());
        Self {
            director: DialogueDirector::new(definitions)
                .expect("developer and narrative dialogue definitions are valid"),
            bark_remaining: 0.0,
            displayed_node: None,
        }
    }
}

impl GameDialogue {
    fn sync_displayed_node(&mut self) {
        let active_node = self
            .director
            .active_view()
            .map(|view| (view.id.clone(), view.node.clone()));
        if self.displayed_node == active_node {
            return;
        }
        self.bark_remaining = if self.director.active_mode() == Some(DialogueMode::Bark) {
            BARK_DURATION
        } else {
            0.0
        };
        self.displayed_node = active_node;
    }
}

impl CameraShake {
    fn kick(&mut self, duration: f32, intensity: f32) {
        self.remaining = self.remaining.max(duration).clamp(0.0, 0.35);
        self.intensity = self.intensity.max(intensity).clamp(0.0, 12.0);
    }
}

#[derive(Component, Clone)]
struct Player {
    base_max_health: u8,
    dash_direction: Vec2,
    dash_remaining: f32,
    dash_cooldown_remaining: f32,
    attack_cooldown_remaining: f32,
    health: u8,
    max_health: u8,
    invulnerability_remaining: f32,
    knockback: Vec2,
    sleep_remaining: f32,
    aim_sway_phase: f32,
    aim_sway_intensity: f32,
}

#[derive(Component)]
struct Projectile {
    velocity: Vec2,
    remaining_seconds: f32,
    ricochets: u8,
    pierces: u8,
    hit_enemies: [Option<Entity>; 2],
    knockback_multiplier: f32,
}

impl Projectile {
    /// Returns whether this hit spends the shot; duplicate hits are ignored.
    fn register_hit(&mut self, enemy: Entity) -> Option<bool> {
        if self.hit_enemies.contains(&Some(enemy)) {
            return None;
        }
        let slot = self.hit_enemies.iter_mut().find(|slot| slot.is_none())?;
        *slot = Some(enemy);
        let spent = self.pierces == 0;
        self.pierces = self.pierces.saturating_sub(1);
        Some(spent)
    }
}

#[derive(Component)]
struct EnemyProjectile {
    velocity: Vec2,
    remaining_seconds: f32,
}

#[derive(Component)]
struct TestEnemy {
    support: support::SupportState,
    shield_source: Option<Entity>,
    broken_shield_source: Option<Entity>,
    encounter_slot: usize,
    health: u8,
    max_health: u8,
    size: Vec2,
    brain: EnemyBrain,
    intent: EnemyIntent,
    hit_flash_remaining: f32,
    knockback: Vec2,
    infected: bool,
    stagger_remaining: f32,
}

#[derive(Component)]
struct TuningReadout;

#[derive(Component)]
struct CompletionReadout;

#[derive(Component)]
struct HudTopReadout;

#[derive(Component)]
struct HudItemReadout;

#[derive(Component)]
struct BossHealthReadout;

#[derive(Component)]
struct MapLegendReadout;

#[derive(Component)]
struct TransitionOverlay;

#[derive(Component)]
struct CutsceneBackdropVisual;

#[derive(Component)]
struct CutsceneReadout;

#[derive(Component)]
struct CutsceneProp;

#[derive(Component)]
struct CutscenePropHandle;

#[derive(Component)]
struct CutscenePropLabel;

#[derive(Component)]
struct SleepReadout;

#[derive(Component)]
struct DialogueReadout;

#[derive(Component)]
struct ItemPickup {
    kind: ItemKind,
}

#[derive(Component)]
struct ItemShaderPreview;

#[derive(Component)]
struct BossVisual {
    owner: Entity,
    goon_king_art: Option<GoonKingArt>,
}

#[derive(Component)]
struct BossBark {
    owner: Entity,
    remaining: f32,
}

const BOSS_BARK_DURATION: f32 = 1.6;
const BOSS_BARK_REPLACEMENT_WINDOW: f32 = 0.35;

#[derive(Component)]
struct FeedbackTransient;

#[derive(Component)]
struct FeedbackParticle {
    velocity: Vec2,
    remaining: f32,
    lifetime: f32,
    angular_velocity: f32,
}

#[derive(Component)]
struct FeedbackPulse {
    remaining: f32,
    lifetime: f32,
    growth: f32,
}

#[derive(Component)]
struct RoomClearBanner {
    remaining: f32,
}

#[derive(Clone, Copy)]
enum TelegraphLayer {
    Base,
    Fill,
}

#[derive(Component)]
struct AttackTelegraphBand {
    owner: Entity,
    ray_index: i8,
    layer: TelegraphLayer,
    last_preview: Option<EnemyAttackPreview>,
    last_origin: Vec2,
    trail_remaining: f32,
}

#[derive(Component)]
struct RecoverySegment {
    owner: Entity,
    index: u8,
}

#[derive(Component)]
struct DoorVisual;

#[derive(Component)]
struct MapTile {
    position: GridPosition,
}

#[derive(Component)]
struct MapTileIcon {
    position: GridPosition,
}

#[derive(Component)]
struct MapVisual;

#[derive(Component)]
struct NarrativeLandmark {
    kind: FloorLandmark,
}

#[derive(Component, Clone, Copy)]
struct RoomObstacle {
    center: Vec2,
    size: Vec2,
}

#[derive(SystemParam)]
struct HitTargets<'w, 's> {
    connection_sources: Query<'w, 's, &'static connection::ConnectionEnemy>,
    projectiles: Query<'w, 's, (Entity, &'static Transform, &'static mut Projectile)>,
    enemy_projectiles: Query<'w, 's, Entity, With<EnemyProjectile>>,
    enemies: Query<'w, 's, (Entity, &'static mut TestEnemy, &'static Transform)>,
}

#[derive(SystemParam)]
struct ProjectileHitState<'w> {
    round: ResMut<'w, CombatRound>,
    shake: ResMut<'w, CameraShake>,
    feedback: ResMut<'w, CombatFeedbackQueue>,
    run: ResMut<'w, RunWorld>,
    visuals: Res<'w, ItemVisualLibrary>,
    checkpoint: ResMut<'w, CheckpointRequest>,
    boss_barks: ResMut<'w, BossBarkQueue>,
}

#[derive(SystemParam)]
struct PlayerDamageState<'w> {
    shake: ResMut<'w, CameraShake>,
    feedback: ResMut<'w, CombatFeedbackQueue>,
    items: Res<'w, PlayerItems>,
    run: ResMut<'w, RunWorld>,
    checkpoint: ResMut<'w, CheckpointRequest>,
}

#[derive(SystemParam)]
struct EnemyUpdateState<'w> {
    lab: Res<'w, CombatLab>,
    items: Res<'w, PlayerItems>,
    run: Res<'w, RunWorld>,
    feedback: ResMut<'w, CombatFeedbackQueue>,
    audio: ResMut<'w, AudioCueQueue>,
    boss_barks: ResMut<'w, BossBarkQueue>,
}

#[derive(SystemParam)]
struct DynamicRoomEntities<'w, 's> {
    enemies: Query<'w, 's, Entity, With<TestEnemy>>,
    projectiles: Query<'w, 's, Entity, With<Projectile>>,
    enemy_projectiles: Query<'w, 's, Entity, With<EnemyProjectile>>,
    pickups: Query<'w, 's, Entity, With<ItemPickup>>,
    doors: Query<'w, 's, Entity, With<DoorVisual>>,
    obstacles: Query<'w, 's, Entity, With<RoomObstacle>>,
    feedback: Query<'w, 's, Entity, With<FeedbackTransient>>,
    landmarks: Query<'w, 's, Entity, With<NarrativeLandmark>>,
}

#[derive(SystemParam)]
struct FloorEntities<'w, 's> {
    assignments: Query<'w, 's, Entity, With<volunteer::Assignment>>,
    center_audio: Query<'w, 's, Entity, With<audio::CenterVoice>>,
    enemies: Query<'w, 's, Entity, With<TestEnemy>>,
    projectiles: Query<'w, 's, Entity, With<Projectile>>,
    enemy_projectiles: Query<'w, 's, Entity, With<EnemyProjectile>>,
    pickups: Query<'w, 's, Entity, With<ItemPickup>>,
    doors: Query<'w, 's, Entity, With<DoorVisual>>,
    obstacles: Query<'w, 's, Entity, With<RoomObstacle>>,
    map_tiles: Query<'w, 's, Entity, With<MapVisual>>,
    feedback: Query<'w, 's, Entity, With<FeedbackTransient>>,
    landmarks: Query<'w, 's, Entity, With<NarrativeLandmark>>,
}

#[derive(SystemParam)]
struct DamageSources<'w, 's> {
    enemies: Query<'w, 's, (&'static mut TestEnemy, &'static Transform)>,
    projectiles: Query<'w, 's, (Entity, &'static Transform), With<EnemyProjectile>>,
}

#[derive(SystemParam)]
struct RunMenuState<'w, 's> {
    volunteer_preview: Res<'w, volunteer::Preview>,
    conveyor: ResMut<'w, volunteer::ConveyorClock>,
    showcase: Res<'w, center_spectacle::ShowcaseConfig>,
    connection: ResMut<'w, connection::ConnectionRuntime>,
    observation: ResMut<'w, observation::Observation>,
    trainer: ResMut<'w, trainer::Trainer>,
    gratitude: ResMut<'w, gratitude::GratitudeClock>,
    screen: ResMut<'w, GameScreen>,
    menu: ResMut<'w, RunMenu>,
    save: ResMut<'w, SaveRuntime>,
    run: ResMut<'w, RunWorld>,
    items: ResMut<'w, PlayerItems>,
    round: ResMut<'w, CombatRound>,
    feedback: ResMut<'w, CombatFeedbackQueue>,
    checkpoint: ResMut<'w, CheckpointRequest>,
    visuals: Res<'w, ItemVisualLibrary>,
    character_visuals: Res<'w, CharacterVisualLibrary>,
    dialogue: ResMut<'w, GameDialogue>,
    audio: ResMut<'w, AudioCueQueue>,
    audio_settings: ResMut<'w, AudioSettings>,
    accessibility: ResMut<'w, AccessibilitySettings>,
    companion: ResMut<'w, CompanionRuntime>,
    cutscenes: ResMut<'w, CutsceneDirector>,
    combat_lab: ResMut<'w, CombatLab>,
    players: Query<'w, 's, (&'static mut Player, &'static mut Transform)>,
}

#[derive(SystemParam)]
struct ItemManagementState<'w> {
    items: ResMut<'w, PlayerItems>,
    round: ResMut<'w, CombatRound>,
    run: ResMut<'w, RunWorld>,
    visuals: Res<'w, ItemVisualLibrary>,
    checkpoint: ResMut<'w, CheckpointRequest>,
}

#[derive(SystemParam)]
struct RoomTransitionState<'w> {
    run: ResMut<'w, RunWorld>,
    items: ResMut<'w, PlayerItems>,
    round: ResMut<'w, CombatRound>,
    visuals: Res<'w, ItemVisualLibrary>,
    character_visuals: Res<'w, CharacterVisualLibrary>,
    feedback: ResMut<'w, CombatFeedbackQueue>,
    checkpoint: ResMut<'w, CheckpointRequest>,
}

#[derive(SystemParam)]
struct ReadoutData<'w, 's> {
    tuning: Res<'w, FeelTuning>,
    round: Res<'w, CombatRound>,
    items: Res<'w, PlayerItems>,
    ai_debug: Res<'w, AiDebug>,
    run: Res<'w, RunWorld>,
    screen: Res<'w, GameScreen>,
    save: Res<'w, SaveRuntime>,
    audio: Res<'w, AudioSettings>,
    developer_hud: Res<'w, DeveloperHud>,
    players: Query<'w, 's, &'static Player>,
    enemies: Query<'w, 's, &'static TestEnemy>,
}

#[derive(SystemParam)]
struct MenuReadoutData<'w> {
    screen: Res<'w, GameScreen>,
    menu: Res<'w, RunMenu>,
    save: Res<'w, SaveRuntime>,
    preferences: Res<'w, PreferenceRuntime>,
    audio: Res<'w, AudioSettings>,
    accessibility: Res<'w, AccessibilitySettings>,
    run: Res<'w, RunWorld>,
    companion: Res<'w, CompanionRuntime>,
    combat_lab: Res<'w, CombatLab>,
}

type CutsceneBackdropQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut BackgroundColor, &'static mut Visibility),
    (
        With<CutsceneBackdropVisual>,
        Without<CutsceneReadout>,
        Without<CutsceneProp>,
        Without<CutscenePropHandle>,
        Without<CutscenePropLabel>,
    ),
>;
type CutsceneReadoutQuery<'w, 's> = Query<
    'w,
    's,
    (&'static mut Text, &'static mut Visibility),
    (
        With<CutsceneReadout>,
        Without<CutsceneBackdropVisual>,
        Without<CutsceneProp>,
        Without<CutscenePropHandle>,
        Without<CutscenePropLabel>,
    ),
>;
type CutscenePropQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut UiTransform,
        &'static mut Visibility,
        &'static mut BackgroundColor,
    ),
    (
        With<CutsceneProp>,
        Without<CutsceneBackdropVisual>,
        Without<CutsceneReadout>,
        Without<CutscenePropHandle>,
        Without<CutscenePropLabel>,
    ),
>;
type CutsceneHandleQuery<'w, 's> = Query<
    'w,
    's,
    &'static mut BackgroundColor,
    (
        With<CutscenePropHandle>,
        Without<CutsceneBackdropVisual>,
        Without<CutsceneProp>,
    ),
>;
type CutsceneLabelQuery<'w, 's> =
    Query<'w, 's, &'static mut Text, (With<CutscenePropLabel>, Without<CutsceneReadout>)>;

#[derive(SystemParam)]
struct CutsceneVisuals<'w, 's> {
    backdrops: CutsceneBackdropQuery<'w, 's>,
    readouts: CutsceneReadoutQuery<'w, 's>,
    props: CutscenePropQuery<'w, 's>,
    handles: CutsceneHandleQuery<'w, 's>,
    labels: CutsceneLabelQuery<'w, 's>,
}

fn setup(
    mut commands: Commands,
    run: Res<RunWorld>,
    items: Res<PlayerItems>,
    initial_health: Res<InitialPlayerHealth>,
    initial_position: Res<InitialPlayerPosition>,
    visuals: Res<ItemVisualLibrary>,
    character_visuals: Res<CharacterVisualLibrary>,
) {
    commands.spawn(Camera2d);

    commands.spawn((
        Sprite::from_color(Color::srgb(0.1, 0.115, 0.15), ROOM_HALF_SIZE * 2.0),
        Transform::from_xyz(0.0, 0.0, -2.0),
    ));

    let wall_color = Color::srgb(0.3, 0.32, 0.4);
    for (position, size) in [
        (
            Vec2::new(0.0, ROOM_HALF_SIZE.y + 8.0),
            Vec2::new(ROOM_HALF_SIZE.x * 2.0 + 16.0, 16.0),
        ),
        (
            Vec2::new(0.0, -ROOM_HALF_SIZE.y - 8.0),
            Vec2::new(ROOM_HALF_SIZE.x * 2.0 + 16.0, 16.0),
        ),
        (
            Vec2::new(ROOM_HALF_SIZE.x + 8.0, 0.0),
            Vec2::new(16.0, ROOM_HALF_SIZE.y * 2.0),
        ),
        (
            Vec2::new(-ROOM_HALF_SIZE.x - 8.0, 0.0),
            Vec2::new(16.0, ROOM_HALF_SIZE.y * 2.0),
        ),
    ] {
        commands.spawn((
            Sprite::from_color(wall_color, size),
            Transform::from_translation(position.extend(-1.0)),
        ));
    }

    let max_health = run
        .upgrades
        .max_health()
        .saturating_sub(items.equipment.effects().max_health_penalty);
    commands
        .spawn((
            Sprite::from_color(Color::srgb(0.35, 0.85, 0.95), PLAYER_SIZE),
            Transform::from_translation(initial_position.0.extend(1.0)),
            Player {
                base_max_health: run.upgrades.max_health(),
                dash_direction: Vec2::ZERO,
                dash_remaining: 0.0,
                dash_cooldown_remaining: 0.0,
                attack_cooldown_remaining: 0.0,
                health: initial_health.0.min(max_health),
                max_health,
                invulnerability_remaining: 0.0,
                knockback: Vec2::ZERO,
                sleep_remaining: 0.0,
                aim_sway_phase: 0.0,
                aim_sway_intensity: 0.0,
            },
        ))
        .with_children(|parent| {
            parent.spawn((
                Sprite::from_color(Color::srgb(0.9, 0.95, 1.0), Vec2::new(22.0, 5.0)),
                Transform::from_xyz(22.0, 0.0, 1.0),
            ));
        });

    if !run.map.current().cleared {
        spawn_room_encounter(&mut commands, run.map.current(), &character_visuals);
    } else if let Some(item) = run.map.current().item_reward.as_ref() {
        spawn_item_pickup(
            &mut commands,
            &visuals,
            item.kind,
            room_reward_position(run.map.current()),
        );
    }
    spawn_map_tiles(&mut commands, &run.map);
    spawn_doors(&mut commands, &run.map);
    spawn_room_obstacles(&mut commands, run.map.current().template);
    spawn_room_landmark(&mut commands, &run);

    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(14.0),
            ..default()
        },
        TextColor(Color::srgb(0.72, 0.78, 0.88)),
        BackgroundColor(Color::srgba(0.02, 0.025, 0.04, 0.9)),
        Node {
            position_type: PositionType::Absolute,
            bottom: px(12.0),
            left: px(16.0),
            padding: UiRect::all(px(10.0)),
            ..default()
        },
        Visibility::Hidden,
        TuningReadout,
    ));
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(20.0),
            ..default()
        },
        TextColor(Color::srgb(0.96, 0.96, 1.0)),
        BackgroundColor(Color::srgba(0.025, 0.03, 0.05, 0.86)),
        Node {
            position_type: PositionType::Absolute,
            top: px(14.0),
            left: px(16.0),
            padding: UiRect::axes(px(13.0), px(8.0)),
            ..default()
        },
        HudTopReadout,
    ));
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(16.0),
            ..default()
        },
        TextColor(Color::srgb(0.88, 0.9, 0.98)),
        BackgroundColor(Color::srgba(0.025, 0.03, 0.05, 0.8)),
        Node {
            position_type: PositionType::Absolute,
            bottom: px(16.0),
            right: px(16.0),
            max_width: px(390.0),
            padding: UiRect::axes(px(12.0), px(8.0)),
            ..default()
        },
        HudItemReadout,
    ));
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(18.0),
            ..default()
        },
        TextColor(Color::srgb(1.0, 0.48, 0.62)),
        BackgroundColor(Color::srgba(0.08, 0.015, 0.035, 0.9)),
        Node {
            position_type: PositionType::Absolute,
            top: px(16.0),
            left: percent(31.0),
            width: percent(38.0),
            padding: UiRect::axes(px(12.0), px(7.0)),
            ..default()
        },
        Visibility::Hidden,
        BossHealthReadout,
    ));
    commands.spawn((
        Text::new("@ current  R reward  + respite  B boss"),
        TextFont {
            font_size: FontSize::Px(12.0),
            ..default()
        },
        TextColor(Color::srgb(0.72, 0.75, 0.84)),
        Node {
            position_type: PositionType::Absolute,
            top: px(218.0),
            right: px(20.0),
            ..default()
        },
        MapLegendReadout,
    ));
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(24.0),
            ..default()
        },
        TextColor(Color::srgb(1.0, 0.9, 0.45)),
        BackgroundColor(Color::srgba(0.025, 0.03, 0.055, 0.96)),
        Node {
            position_type: PositionType::Absolute,
            top: percent(22.0),
            left: percent(27.0),
            width: percent(46.0),
            padding: UiRect::all(px(28.0)),
            ..default()
        },
        CompletionReadout,
    ));
    commands.spawn((
        Text::new(""),
        TextColor(Color::srgb(0.75, 0.82, 1.0)),
        Node {
            position_type: PositionType::Absolute,
            top: percent(46.0),
            left: percent(46.0),
            ..default()
        },
        SleepReadout,
    ));
    commands.spawn((
        Text::new(""),
        TextColor(Color::srgb(0.95, 0.95, 1.0)),
        BackgroundColor(Color::srgba(0.035, 0.04, 0.07, 0.94)),
        Node {
            position_type: PositionType::Absolute,
            bottom: px(24.0),
            left: percent(14.0),
            width: percent(72.0),
            padding: UiRect::all(px(16.0)),
            ..default()
        },
        Visibility::Hidden,
        DialogueReadout,
    ));
    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            left: px(0.0),
            top: px(0.0),
            width: percent(100.0),
            height: percent(100.0),
            ..default()
        },
        BackgroundColor(Color::srgb(0.015, 0.018, 0.03)),
        Visibility::Hidden,
        GlobalZIndex(CUTSCENE_BACKDROP_Z),
        CutsceneBackdropVisual,
    ));
    commands.spawn((
        Text::new(""),
        TextFont {
            font_size: FontSize::Px(23.0),
            ..default()
        },
        TextColor(Color::srgb(0.94, 0.96, 1.0)),
        BackgroundColor(Color::srgb(0.045, 0.055, 0.085)),
        Node {
            position_type: PositionType::Absolute,
            top: percent(5.0),
            left: percent(18.0),
            width: percent(64.0),
            padding: UiRect::all(px(24.0)),
            ..default()
        },
        Visibility::Hidden,
        GlobalZIndex(CUTSCENE_TEXT_Z),
        CutsceneReadout,
    ));
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: percent(50.0),
                top: percent(38.0),
                width: px(180.0),
                height: px(110.0),
                ..default()
            },
            BackgroundColor(Color::srgb(0.82, 0.12, 0.22)),
            UiTransform::from_rotation(Rot2::radians(-0.55)),
            Visibility::Hidden,
            GlobalZIndex(CUTSCENE_PROP_Z),
            CutsceneProp,
        ))
        .with_children(|parent| {
            parent.spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: px(74.0),
                    top: px(88.0),
                    width: px(32.0),
                    height: px(125.0),
                    ..default()
                },
                BackgroundColor(Color::srgb(0.55, 0.31, 0.15)),
                CutscenePropHandle,
            ));
            parent.spawn((
                Text::new("$190\nPRO"),
                TextFont {
                    font_size: FontSize::Px(25.0),
                    ..default()
                },
                TextColor(Color::WHITE),
                Node {
                    position_type: PositionType::Absolute,
                    left: px(55.0),
                    top: px(24.0),
                    ..default()
                },
                CutscenePropLabel,
            ));
        });
    commands.spawn((
        Node {
            position_type: PositionType::Absolute,
            left: px(0.0),
            top: px(0.0),
            width: percent(100.0),
            height: percent(100.0),
            ..default()
        },
        BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)),
        GlobalZIndex(100),
        Interaction::None,
        TransitionOverlay,
    ));
}

fn dialogue_not_modal(dialogue: Res<GameDialogue>) -> bool {
    !dialogue.director.is_modal()
}

fn meeting_inactive(run: Res<RunWorld>) -> bool {
    run.connection != Some(connection::ConnectionStage::Meeting)
}

fn gameplay_simulation_active(
    screen: Res<GameScreen>,
    run: Res<RunWorld>,
    showcase: Option<Res<volunteer_scene::Showcase>>,
    lab: Option<Res<CombatLab>>,
) -> bool {
    *screen == GameScreen::Gameplay
        && !showcase
            .zip(lab)
            .is_some_and(|(showcase, lab)| showcase.active(&lab))
        && matches!(run.phase, RunPhase::Playing | RunPhase::ConnectionCenter)
}

fn update_cutscene(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mut screen: ResMut<GameScreen>,
    mut cutscenes: ResMut<CutsceneDirector>,
) {
    if *screen != GameScreen::Cutscene {
        return;
    }
    let advance = keys.just_pressed(KeyCode::Enter) || keys.just_pressed(KeyCode::Space);
    let completion = cutscenes.tick(
        time.delta_secs(),
        advance,
        keys.just_pressed(KeyCode::Escape),
    );
    if let Some(completion) = completion {
        match completion {
            CutsceneCompletion::EnterGameplay => *screen = GameScreen::Gameplay,
            CutsceneCompletion::ShowExtractionSummary => *screen = GameScreen::Gameplay,
            CutsceneCompletion::ReturnToTitle => *screen = GameScreen::Title,
            CutsceneCompletion::FinishMeeting => {}
        }
    }
}

fn poll_companion(
    mut companion: ResMut<CompanionRuntime>,
    screen: Res<GameScreen>,
    mut run: ResMut<RunWorld>,
    mut checkpoint: ResMut<CheckpointRequest>,
    mut audio: ResMut<AudioCueQueue>,
) {
    if !companion.enabled {
        companion.cancel_pending();
        let _ = companion.poll();
        return;
    }
    if *screen != GameScreen::Gameplay {
        return;
    }
    let Some((intent, result)) = companion.poll() else {
        return;
    };
    let Ok(advice) = result else {
        return;
    };
    if run.phase != RunPhase::BossReflection {
        companion.reset();
        return;
    }
    if intent == CompanionIntent::Advise {
        companion.show_advice(advice);
        return;
    }
    let choice = companion_run_choice(advice.choice);
    if run.resolve_boss_reflection(choice) {
        checkpoint.active();
        audio.emit(AudioCue::MenuConfirm, run.floor_number ^ 0xc0de);
        companion.show_applied(advice);
    } else {
        companion.reset();
    }
}

const fn companion_run_choice(choice: CompanionChoice) -> BossReflectionChoice {
    match choice {
        CompanionChoice::HideBehindHobby => BossReflectionChoice::HideBehindHobby,
        CompanionChoice::AdmitNeed => BossReflectionChoice::AdmitNeed,
    }
}

fn reflection_companion_request(run: &RunSession) -> Option<CompanionRequest> {
    let boss = run.map.current().encounter.first()?.kind;
    let script = reflection_script(boss);
    let boss = match boss {
        EncounterEnemyKind::DinkTank => "dink_tank",
        EncounterEnemyKind::GoonKing => "goon_king",
        EncounterEnemyKind::VolunteerBoss => "volunteer_boss",
        EncounterEnemyKind::Lunger
        | EncounterEnemyKind::SupplyCart
        | EncounterEnemyKind::VolunteerCoordinator
        | EncounterEnemyKind::RangedCoward
        | EncounterEnemyKind::AccountabilityPartner
        | EncounterEnemyKind::AffirmationDispenser => return None,
    };
    Some(CompanionRequest {
        boss,
        floor_number: run.floor_number,
        avoidance: run.reflection.avoidance,
        vulnerability: run.reflection.vulnerability,
        avoidance_label: script.avoidance_choice,
        vulnerability_label: script.vulnerability_choice,
    })
}

fn sync_audio_soundscape(
    screen: Res<GameScreen>,
    run: Res<RunWorld>,
    enemies: Query<Entity, With<TestEnemy>>,
    mut mixer: ResMut<AudioMixer>,
) {
    if *screen == GameScreen::Paused && run.connection.is_some() {
        return;
    }
    let soundscape = match (*screen, run.phase) {
        (GameScreen::Gameplay, _)
            if matches!(
                run.connection,
                Some(
                    connection::ConnectionStage::Approach
                        | connection::ConnectionStage::Meeting
                        | connection::ConnectionStage::Complete
                )
            ) =>
        {
            Soundscape::Silent
        }
        (GameScreen::Gameplay, RunPhase::ConnectionCenter) => Soundscape::Center,
        (
            GameScreen::Title | GameScreen::Cutscene | GameScreen::Paused | GameScreen::Settings,
            _,
        ) => Soundscape::Menu,
        (GameScreen::Gameplay, RunPhase::Extracted | RunPhase::Defeated) => Soundscape::Menu,
        (GameScreen::Gameplay, RunPhase::BossReflection | RunPhase::ExtractionDecision) => {
            Soundscape::Explore
        }
        (GameScreen::Gameplay, RunPhase::Playing) if run.map.current().kind == RoomKind::Boss => {
            Soundscape::Boss
        }
        (GameScreen::Gameplay, RunPhase::Playing) if !enemies.is_empty() => Soundscape::Combat,
        (GameScreen::Gameplay, RunPhase::Playing) => Soundscape::Explore,
    };
    mixer.set_soundscape(soundscape);
}

fn combat_not_stopped(hit_stop: Res<HitStop>, accessibility: Res<AccessibilitySettings>) -> bool {
    accessibility.hit_stop_percent == 0 || hit_stop.remaining <= 0.0
}

fn update_hit_stop(time: Res<Time>, mut hit_stop: ResMut<HitStop>) {
    hit_stop.remaining = (hit_stop.remaining - time.delta_secs()).max(0.0);
}

fn update_dialogue(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    screen: Res<GameScreen>,
    mut dialogue: ResMut<GameDialogue>,
) {
    if *screen == GameScreen::Gameplay && keys.just_pressed(KeyCode::F4) {
        let _ = dialogue.director.queue(developer_conversation_id());
    }
    if *screen == GameScreen::Gameplay && keys.just_pressed(KeyCode::F5) {
        let _ = dialogue.director.queue_once(developer_bark_id());
    }
    dialogue.sync_displayed_node();

    if dialogue.director.is_modal() {
        if keys.just_pressed(KeyCode::ArrowUp) {
            dialogue.director.select_previous();
        } else if keys.just_pressed(KeyCode::ArrowDown) {
            dialogue.director.select_next();
        } else if keys.just_pressed(KeyCode::Enter) {
            dialogue.director.advance();
        } else if keys.just_pressed(KeyCode::Escape) {
            dialogue.director.dismiss();
        }
    } else if dialogue.director.active_mode() == Some(DialogueMode::Bark) {
        dialogue.bark_remaining = (dialogue.bark_remaining - time.delta_secs()).max(0.0);
        if dialogue.bark_remaining <= 0.0 {
            dialogue.director.advance();
        }
    }

    dialogue.sync_displayed_node();
}

fn spawn_room_obstacles(commands: &mut Commands, template: RoomTemplate) {
    for (center, size) in room_obstacle_layout(template) {
        let owner = commands
            .spawn((
                Sprite::from_color(Color::srgb(0.24, 0.27, 0.34), size),
                Transform::from_translation(center.extend(0.2)),
                RoomObstacle { center, size },
            ))
            .id();
        if matches!(
            template,
            RoomTemplate::TwinPillars | RoomTemplate::BossArena
        ) {
            obstacle_visual::spawn_pillar(commands, owner, size);
        }
    }
}

fn spawn_room_landmark(commands: &mut Commands, run: &RunSession) {
    let Some(placement) = floor_landmarks(&run.map, run.root_seed, run.floor_number)
        .into_iter()
        .find(|placement| placement.room == run.map.current_position())
    else {
        return;
    };
    let position = Vec2::new(
        f32::from(placement.position[0]),
        f32::from(placement.position[1]),
    );
    commands
        .spawn((
            Transform::from_translation(position.extend(0.3)),
            Visibility::Visible,
            NarrativeLandmark {
                kind: placement.kind,
            },
        ))
        .with_children(|parent| {
            for cluster in landmark_art(placement.kind) {
                parent.spawn((
                    Sprite::from_color(
                        landmark_cluster_color(cluster.color),
                        Vec2::new(f32::from(cluster.size[0]), f32::from(cluster.size[1])) * 4.0,
                    ),
                    Transform::from_xyz(
                        f32::from(cluster.offset[0]) * 4.0,
                        f32::from(cluster.offset[1]) * 4.0,
                        f32::from(cluster.color) * 0.01,
                    ),
                ));
            }
        });
}

fn landmark_cluster_color(index: u8) -> Color {
    match index {
        0 => Color::srgb(0.12, 0.14, 0.18),
        1 => Color::srgb(0.88, 0.84, 0.7),
        2 => Color::srgb(0.36, 0.48, 0.58),
        3 => Color::srgb(0.22, 0.72, 0.66),
        _ => Color::srgb(0.94, 0.78, 0.18),
    }
}

fn trigger_landmark_observations(
    mut run: ResMut<RunWorld>,
    mut dialogue: ResMut<GameDialogue>,
    mut checkpoint: ResMut<CheckpointRequest>,
    players: Query<&Transform, With<Player>>,
    landmarks: Query<(&NarrativeLandmark, &Transform), Without<Player>>,
) {
    let Ok(player) = players.single() else {
        return;
    };
    for (landmark, transform) in &landmarks {
        if run.has_observed_landmark(landmark.kind)
            || player
                .translation
                .truncate()
                .distance_squared(transform.translation.truncate())
                > 110.0_f32.powi(2)
        {
            continue;
        }
        let queued = dialogue
            .director
            .queue(landmark_dialogue_id(landmark.kind))
            .unwrap_or(false);
        if queued && run.observe_landmark(landmark.kind) {
            checkpoint.active();
        }
    }
}

fn room_obstacle_layout(template: RoomTemplate) -> Vec<(Vec2, Vec2)> {
    match template {
        RoomTemplate::Open => vec![],
        RoomTemplate::CenterBlock => vec![(Vec2::ZERO, Vec2::new(150.0, 110.0))],
        RoomTemplate::TwinPillars => vec![
            (Vec2::new(-150.0, 0.0), Vec2::new(80.0, 160.0)),
            (Vec2::new(150.0, 0.0), Vec2::new(80.0, 160.0)),
        ],
        RoomTemplate::SplitLane => vec![
            (Vec2::new(0.0, 155.0), Vec2::new(220.0, 70.0)),
            (Vec2::new(0.0, -155.0), Vec2::new(220.0, 70.0)),
        ],
        RoomTemplate::BossArena => vec![
            (Vec2::new(-220.0, 135.0), Vec2::new(60.0, 120.0)),
            (Vec2::new(220.0, 135.0), Vec2::new(60.0, 120.0)),
            (Vec2::new(-220.0, -135.0), Vec2::new(60.0, 120.0)),
            (Vec2::new(220.0, -135.0), Vec2::new(60.0, 120.0)),
        ],
    }
}

fn spawn_map_tiles(commands: &mut Commands, map: &DungeonMap) {
    for (position, _) in map.iter() {
        let offset = Vec2::new(
            position.x as f32 * MAP_TILE_STEP,
            position.y as f32 * MAP_TILE_STEP,
        );
        commands.spawn((
            Sprite::from_color(Color::srgb(0.12, 0.13, 0.16), Vec2::splat(14.0)),
            Transform::from_translation((MAP_ORIGIN + offset).extend(8.0)),
            MapTile { position },
            MapVisual,
        ));
        commands.spawn((
            Text2d::new(""),
            TextFont {
                font_size: FontSize::Px(12.0),
                ..default()
            },
            TextColor(Color::WHITE),
            Transform::from_translation((MAP_ORIGIN + offset).extend(9.0)),
            MapTileIcon { position },
            MapVisual,
        ));
    }
}

fn spawn_doors(commands: &mut Commands, map: &DungeonMap) {
    for direction in map.doors(map.current_position()) {
        let (position, size) = match direction {
            RoomDirection::North => (Vec2::new(0.0, ROOM_HALF_SIZE.y), Vec2::new(90.0, 18.0)),
            RoomDirection::East => (Vec2::new(ROOM_HALF_SIZE.x, 0.0), Vec2::new(18.0, 90.0)),
            RoomDirection::South => (Vec2::new(0.0, -ROOM_HALF_SIZE.y), Vec2::new(90.0, 18.0)),
            RoomDirection::West => (Vec2::new(-ROOM_HALF_SIZE.x, 0.0), Vec2::new(18.0, 90.0)),
        };
        commands.spawn((
            Sprite::from_color(Color::srgb(0.55, 0.12, 0.16), size),
            Transform::from_translation(position.extend(2.0)),
            DoorVisual,
        ));
    }
}

fn spawn_room_encounter(
    commands: &mut Commands,
    room: &RoomState,
    character_visuals: &CharacterVisualLibrary,
) {
    for (slot, enemy) in room.encounter.iter().enumerate() {
        if !enemy.defeated {
            spawn_enemy(
                commands,
                slot,
                enemy.kind,
                enemy.health_bonus,
                if let Some(placement) = room.trainer {
                    if enemy.kind == EncounterEnemyKind::AffirmationDispenser {
                        placement.direction() * 360.0 + Vec2::Y * 140.0
                    } else {
                        placement.direction() * 400.0
                    }
                } else if enemy.kind == EncounterEnemyKind::AccountabilityPartner {
                    pod_scene::POD_POSITION
                } else if enemy.kind == EncounterEnemyKind::AffirmationDispenser {
                    support::spawn_position(room.template)
                } else {
                    encounter_spawn_position(room.template, slot)
                },
                character_visuals,
            );
        }
    }
}

fn spawn_enemy(
    commands: &mut Commands,
    encounter_slot: usize,
    kind: EncounterEnemyKind,
    health_bonus: u8,
    position: Vec2,
    character_visuals: &CharacterVisualLibrary,
) -> Entity {
    let (brain, health, size, color) = match kind {
        EncounterEnemyKind::SupplyCart => (
            EnemyBrain::volunteer(EnemyArchetype::SupplyCart),
            10,
            Vec2::new(48.0, 40.0),
            Color::srgb(0.60, 0.40, 0.16),
        ),
        EncounterEnemyKind::VolunteerCoordinator => (
            EnemyBrain::volunteer(EnemyArchetype::VolunteerCoordinator),
            6,
            Vec2::new(32.0, 40.0),
            Color::srgb(0.32, 0.46, 0.58),
        ),
        EncounterEnemyKind::VolunteerBoss => (
            EnemyBrain::volunteer(EnemyArchetype::VolunteerBoss),
            BOSS_MAX_HEALTH,
            Vec2::new(80.0, 64.0),
            Color::srgb(0.60, 0.40, 0.16),
        ),
        EncounterEnemyKind::AffirmationDispenser => (
            EnemyBrain::affirmation_dispenser(),
            6,
            Vec2::new(40.0, 48.0),
            Color::srgb(0.7, 0.75, 0.6),
        ),
        EncounterEnemyKind::AccountabilityPartner => (
            EnemyBrain::accountability_partner(),
            18,
            Vec2::new(72.0, 64.0),
            Color::srgb(0.7, 0.77, 0.64),
        ),
        EncounterEnemyKind::Lunger => (
            EnemyBrain::lunger(),
            LUNGER_MAX_HEALTH,
            ENEMY_SIZE,
            Color::srgb(0.72, 0.3, 0.9),
        ),
        EncounterEnemyKind::RangedCoward => (
            EnemyBrain::ranged_coward(),
            COWARD_MAX_HEALTH,
            ENEMY_SIZE,
            Color::srgb(0.2, 0.75, 0.72),
        ),
        EncounterEnemyKind::DinkTank => (
            EnemyBrain::dink_tank(),
            BOSS_MAX_HEALTH,
            BOSS_SIZE,
            Color::srgb(0.2, 0.75, 0.72),
        ),
        EncounterEnemyKind::GoonKing => (
            EnemyBrain::goon_king(),
            BOSS_MAX_HEALTH,
            BOSS_SIZE,
            Color::srgb(0.85, 0.18, 0.48),
        ),
    };
    let brain = brain.with_opening_delay(encounter_slot as f32 * 0.22);
    let health = health.saturating_add(health_bonus);
    let mut owner_commands = commands.spawn((
        Transform::from_translation(position.extend(0.5)),
        Visibility::Visible,
        TestEnemy {
            support: support::SupportState::default(),
            shield_source: None,
            broken_shield_source: None,
            encounter_slot,
            health,
            max_health: health,
            size,
            brain,
            intent: EnemyIntent::IDLE,
            hit_flash_remaining: 0.0,
            knockback: Vec2::ZERO,
            infected: false,
            stagger_remaining: 0.0,
        },
    ));
    if !kind.is_boss() || kind == EncounterEnemyKind::VolunteerBoss {
        owner_commands.insert(Sprite::from_color(color, size));
    }
    let owner = owner_commands.id();
    if matches!(
        kind,
        EncounterEnemyKind::SupplyCart
            | EncounterEnemyKind::VolunteerCoordinator
            | EncounterEnemyKind::VolunteerBoss
    ) {
        volunteer::spawn_enemy_art(commands, owner, kind);
    }
    if kind == EncounterEnemyKind::AccountabilityPartner {
        spawn_partner_art(commands, owner);
    }
    if kind == EncounterEnemyKind::AffirmationDispenser {
        environment::spawn_dispenser_art(commands, owner);
    }
    if matches!(
        kind,
        EncounterEnemyKind::DinkTank | EncounterEnemyKind::GoonKing
    ) {
        commands.entity(owner).with_children(|parent| {
            let (sprite, goon_king_art) = match kind {
                EncounterEnemyKind::DinkTank => (character_visuals.dink_tank_sprite(), None),
                EncounterEnemyKind::GoonKing => (
                    character_visuals.goon_king_sprite(GoonKingArt::Idle),
                    Some(GoonKingArt::Idle),
                ),
                EncounterEnemyKind::Lunger
                | EncounterEnemyKind::RangedCoward
                | EncounterEnemyKind::AccountabilityPartner
                | EncounterEnemyKind::AffirmationDispenser => {
                    unreachable!("only boss kinds receive boss visuals")
                }
                _ => unreachable!("volunteer boss uses its own rig"),
            };
            parent.spawn((
                sprite,
                Transform::default(),
                BossVisual {
                    owner,
                    goon_king_art,
                },
            ));
        });
    }
    spawn_attack_visual_rig(commands, owner);
    owner
}

fn spawn_attack_visual_rig(commands: &mut Commands, owner: Entity) {
    for ray_index in -1..=1 {
        for layer in [TelegraphLayer::Base, TelegraphLayer::Fill] {
            commands.spawn((
                Sprite::from_color(Color::NONE, Vec2::ONE),
                Transform::from_xyz(0.0, 0.0, 0.25),
                Visibility::Hidden,
                AttackTelegraphBand {
                    owner,
                    ray_index,
                    layer,
                    last_preview: None,
                    last_origin: Vec2::ZERO,
                    trail_remaining: 0.0,
                },
            ));
        }
    }
    for index in 0..4 {
        commands.spawn((
            Sprite::from_color(Color::NONE, Vec2::ONE),
            Transform::from_xyz(0.0, 0.0, 0.28),
            Visibility::Hidden,
            RecoverySegment { owner, index },
        ));
    }
}

fn encounter_spawn_position(template: RoomTemplate, slot: usize) -> Vec2 {
    let positions: &[Vec2] = match template {
        RoomTemplate::Open => &[
            Vec2::new(300.0, 0.0),
            Vec2::new(170.0, -160.0),
            Vec2::new(250.0, 170.0),
            Vec2::new(-250.0, -170.0),
        ],
        RoomTemplate::CenterBlock => &[
            Vec2::new(300.0, -150.0),
            Vec2::new(300.0, 150.0),
            Vec2::new(-260.0, 170.0),
            Vec2::new(-260.0, -170.0),
        ],
        RoomTemplate::TwinPillars => &[
            Vec2::new(-150.0, 200.0),
            Vec2::new(310.0, 0.0),
            Vec2::new(150.0, -200.0),
            Vec2::new(-310.0, 0.0),
        ],
        RoomTemplate::SplitLane => &[
            Vec2::new(300.0, 0.0),
            Vec2::new(-280.0, -130.0),
            Vec2::new(-280.0, 130.0),
            Vec2::new(300.0, 180.0),
        ],
        RoomTemplate::BossArena => &[
            Vec2::new(0.0, 0.0),
            Vec2::new(350.0, 0.0),
            Vec2::new(0.0, 220.0),
        ],
    };
    positions[slot % positions.len()]
}

fn room_reward_position(room: &RoomState) -> Vec2 {
    if room.pod.is_some() {
        pod_scene::POD_POSITION + Vec2::new(100.0, 0.0)
    } else if room.template == RoomTemplate::CenterBlock {
        Vec2::new(0.0, -150.0)
    } else {
        Vec2::ZERO
    }
}

fn spawn_item_pickup(
    commands: &mut Commands,
    visuals: &ItemVisualLibrary,
    kind: ItemKind,
    position: Vec2,
) {
    let entity = spawn_item_visual(commands, visuals, kind, position);
    commands.entity(entity).insert(ItemPickup { kind });
}

fn spawn_item_visual(
    commands: &mut Commands,
    visuals: &ItemVisualLibrary,
    kind: ItemKind,
    position: Vec2,
) -> Entity {
    spawn_item_visual_scaled(commands, visuals, kind, position, 1.0)
}

fn spawn_item_visual_scaled(
    commands: &mut Commands,
    visuals: &ItemVisualLibrary,
    kind: ItemKind,
    position: Vec2,
    display_scale: f32,
) -> Entity {
    let mut entity = commands.spawn((
        Transform::from_translation(position.extend(0.8)),
        Visibility::Visible,
        ItemVisualMotion::new_scaled(kind, position, display_scale),
    ));
    entity
        .with_children(|parent| match kind {
            ItemKind::UsedTampon => {
                for layer in UsedTamponVisualLayer::ALL {
                    parent.spawn((
                        visuals.used_tampon_sprite(layer),
                        Transform::default(),
                        Visibility::Visible,
                        ItemVisualLayer::UsedTampon(layer),
                    ));
                }
            }
            ItemKind::SpikedDrink => {
                for layer in SpikedDrinkVisualLayer::ALL {
                    parent.spawn((
                        visuals.spiked_drink_sprite(layer),
                        Transform::default(),
                        Visibility::Visible,
                        ItemVisualLayer::SpikedDrink(layer),
                    ));
                }
                for layer in SpikedDrinkVisualLayer::ALL {
                    parent.spawn((
                        visuals.mesh(),
                        visuals.spiked_drink_material(layer),
                        Transform::default(),
                        Visibility::Visible,
                        ItemVisualLayer::SpikedDrink(layer),
                    ));
                }
            }
            ItemKind::FoundInMomsDrawer => {
                for layer in MomsDrawerVisualLayer::ALL {
                    parent.spawn((
                        visuals.moms_drawer_sprite(layer),
                        Transform::default(),
                        Visibility::Visible,
                        ItemVisualLayer::FoundInMomsDrawer(layer),
                    ));
                }
            }
        })
        .id()
}

fn toggle_item_shader_preview(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    visuals: Res<ItemVisualLibrary>,
    previews: Query<Entity, With<ItemShaderPreview>>,
) {
    if !keys.just_pressed(KeyCode::F6) {
        return;
    }
    if previews.is_empty() {
        for (kind, label, position) in [
            (
                ItemKind::UsedTampon,
                "USED TAMPON",
                Vec2::new(-165.0, -105.0),
            ),
            (
                ItemKind::SpikedDrink,
                "SPIKED DRINK",
                Vec2::new(0.0, -105.0),
            ),
            (
                ItemKind::FoundInMomsDrawer,
                "FOUND IN MOM'S DRAWER",
                Vec2::new(165.0, -105.0),
            ),
        ] {
            let entity = spawn_item_visual_scaled(&mut commands, &visuals, kind, position, 2.0);
            commands
                .entity(entity)
                .insert(ItemShaderPreview)
                .with_children(|parent| {
                    parent.spawn((
                        Text2d::new(label),
                        TextColor(Color::WHITE),
                        Transform::from_xyz(0.0, -45.0, 0.5).with_scale(Vec3::splat(0.55)),
                    ));
                });
        }
    } else {
        for entity in &previews {
            commands.entity(entity).despawn();
        }
    }
}

fn manage_items(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ItemManagementState,
    mut players: Query<(&mut Player, &Transform)>,
    pickups: Query<(Entity, &Transform, &ItemPickup)>,
) {
    if keys.just_pressed(KeyCode::KeyI) {
        state.items.inspect_open = !state.items.inspect_open;
    }
    if keys.just_pressed(KeyCode::KeyQ) && state.round.item_prompt_visible {
        state.round.item_prompt_visible = false;
    }
    let Ok((mut player, player_transform)) = players.single_mut() else {
        return;
    };

    if keys.just_pressed(KeyCode::KeyX)
        && state
            .run
            .map
            .current()
            .pod
            .is_none_or(|pod| pod.state != pod::PodState::Active)
        && state
            .items
            .equipment
            .drop_into(&mut state.run.map.current_mut().item_reward)
    {
        let kind = state
            .run
            .map
            .current()
            .item_reward
            .as_ref()
            .expect("successful drop stores the item")
            .kind;
        spawn_item_pickup(
            &mut commands,
            &state.visuals,
            kind,
            player_transform.translation.truncate(),
        );
        state.round.item_prompt_visible = true;
        apply_item_health(&mut player, &state.items.equipment);
        player.aim_sway_intensity = 0.0;
        state.checkpoint.active();
    }
    if !keys.just_pressed(KeyCode::KeyE) {
        return;
    }
    for (entity, pickup_transform, pickup) in &pickups {
        if player_transform
            .translation
            .truncate()
            .distance(pickup_transform.translation.truncate())
            <= 70.0
        {
            let Some(offered_kind) = state
                .run
                .map
                .current()
                .item_reward
                .as_ref()
                .map(|item| item.kind)
            else {
                continue;
            };
            if offered_kind != pickup.kind {
                continue;
            }
            if !state
                .items
                .equipment
                .exchange_with(&mut state.run.map.current_mut().item_reward)
            {
                continue;
            }
            commands.entity(entity).despawn();
            if let Some(displaced) = state.run.map.current().item_reward.as_ref() {
                spawn_item_pickup(
                    &mut commands,
                    &state.visuals,
                    displaced.kind,
                    pickup_transform.translation.truncate(),
                );
                state.round.item_prompt_visible = true;
            } else {
                state.round.item_prompt_visible = false;
            }
            apply_item_health(&mut player, &state.items.equipment);
            player.aim_sway_intensity = 0.0;
            state.checkpoint.active();
            break;
        }
    }
}

fn apply_item_health(player: &mut Player, equipment: &Equipment) {
    player.max_health = player
        .base_max_health
        .saturating_sub(equipment.effects().max_health_penalty);
    player.health = player.health.min(player.max_health);
}

fn tune_feel(
    keys: Res<ButtonInput<KeyCode>>,
    developer_hud: Res<DeveloperHud>,
    mut tuning: ResMut<FeelTuning>,
    mut ai_debug: ResMut<AiDebug>,
) {
    if !developer_hud.visible {
        return;
    }
    if keys.just_pressed(KeyCode::ArrowUp) {
        tuning.adjust_speed(25.0);
    }
    if keys.just_pressed(KeyCode::ArrowDown) {
        tuning.adjust_speed(-25.0);
    }
    if keys.just_pressed(KeyCode::ArrowRight) {
        tuning.adjust_dash(0.25);
    }
    if keys.just_pressed(KeyCode::ArrowLeft) {
        tuning.adjust_dash(-0.25);
    }
    if keys.just_pressed(KeyCode::PageUp) {
        tuning.adjust_projectile_speed(50.0);
    }
    if keys.just_pressed(KeyCode::PageDown) {
        tuning.adjust_projectile_speed(-50.0);
    }
    if keys.just_pressed(KeyCode::KeyR) {
        *tuning = FeelTuning::default();
    }
    if keys.just_pressed(KeyCode::F3) {
        ai_debug.enabled = !ai_debug.enabled;
    }
}

fn toggle_developer_hud(keys: Res<ButtonInput<KeyCode>>, mut developer_hud: ResMut<DeveloperHud>) {
    if keys.just_pressed(KeyCode::F10) {
        developer_hud.visible = !developer_hud.visible;
    }
}

fn update_run_menu(
    mut commands: Commands,
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mut exits: MessageWriter<AppExit>,
    mut state: RunMenuState,
    entities: FloorEntities,
) {
    state.menu.input_lock_remaining =
        (state.menu.input_lock_remaining - time.delta_secs()).max(0.0);
    if let Some(encounter) = state.combat_lab.launch_connection.take() {
        state.combat_lab.launch_observation = false;
        state.combat_lab.next_encounter = CombatLabEncounter::ALL
            .iter()
            .position(|candidate| *candidate == encounter)
            .expect("registered connection preview");
        enter_combat_lab(&mut commands, &mut state, &entities);
        return;
    }
    if std::mem::take(&mut state.combat_lab.launch_observation) {
        state.combat_lab.next_encounter = CombatLabEncounter::ALL
            .iter()
            .position(|encounter| *encounter == CombatLabEncounter::ObservationPreview)
            .expect("registered observation preview");
        enter_combat_lab(&mut commands, &mut state, &entities);
        return;
    }
    if keys.just_pressed(KeyCode::F7) {
        state.audio_settings.muted = !state.audio_settings.muted;
    }
    if keys.just_pressed(KeyCode::F8) {
        state.audio_settings.master_volume =
            (state.audio_settings.master_volume - 0.1).clamp(0.0, 1.0);
    }
    if keys.just_pressed(KeyCode::F9) {
        state.audio_settings.master_volume =
            (state.audio_settings.master_volume + 0.1).clamp(0.0, 1.0);
    }
    if state.dialogue.director.is_modal() {
        return;
    }
    if *state.screen == GameScreen::Title {
        if keys.just_pressed(KeyCode::F6) {
            state.menu.catalog_open = !state.menu.catalog_open;
        }
        if state.menu.catalog_open {
            if keys.just_pressed(KeyCode::Escape) {
                state.menu.catalog_open = false;
                return;
            }
            let mut candidate = state.save.profile.clone();
            let mut changed = false;
            for (index, key) in [
                KeyCode::Digit1,
                KeyCode::Digit2,
                KeyCode::Digit3,
                KeyCode::Digit4,
                KeyCode::Digit5,
                KeyCode::Digit6,
                KeyCode::Digit7,
            ]
            .into_iter()
            .enumerate()
            {
                if keys.just_pressed(key) {
                    changed |= candidate.buy(index);
                }
            }
            if keys.just_pressed(KeyCode::Tab) {
                candidate.cycle_starter();
                changed = true;
            }
            if changed {
                let loaded = state.save.journal.load();
                match loaded {
                    Ok(saved) => {
                        let record =
                            saved
                                .map(|save| save.record)
                                .unwrap_or(SaveRecord::Inactive {
                                    last_seed: state.run.root_seed,
                                });
                        match state.save.journal.store_with_profile(&record, &candidate) {
                            Ok(generation) => {
                                state.save.profile = candidate;
                                state.save.generation = generation;
                                state.save.error = None;
                            }
                            Err(error) => state.save.error = Some(error.to_string()),
                        }
                    }
                    Err(error) => state.save.error = Some(error.to_string()),
                }
            }
            return;
        }
    }
    if *state.screen == GameScreen::Cutscene {
        return;
    }
    if state.combat_lab.is_active() {
        if keys.just_pressed(KeyCode::Escape) {
            exit_combat_lab(&mut commands, &mut state, &entities);
        } else if keys.just_pressed(KeyCode::F12) {
            load_next_combat_lab_encounter(&mut commands, &mut state, &entities);
        } else if keys.just_pressed(KeyCode::KeyP)
            && matches!(
                state.combat_lab.current,
                Some(CombatLabEncounter::ConnectionMeeting | CombatLabEncounter::Volunteer(_))
            )
        {
            *state.screen = if *state.screen == GameScreen::Paused {
                GameScreen::Gameplay
            } else {
                GameScreen::Paused
            };
        } else if keys.just_pressed(KeyCode::KeyR)
            && state.combat_lab.current.is_some_and(|encounter| {
                matches!(
                    encounter,
                    CombatLabEncounter::Volunteer(_)
                        | CombatLabEncounter::TrainerTarget
                        | CombatLabEncounter::TrainerLunger
                        | CombatLabEncounter::TrainerSupport
                        | CombatLabEncounter::ObservationPreview
                        | CombatLabEncounter::ObservationCombat
                        | CombatLabEncounter::ConnectionFull
                        | CombatLabEncounter::ConnectionPreparation
                        | CombatLabEncounter::ConnectionGate
                        | CombatLabEncounter::AutomaticTarget
                        | CombatLabEncounter::AutomaticFight
                        | CombatLabEncounter::ConnectionDetour
                        | CombatLabEncounter::ConnectionProtection
                        | CombatLabEncounter::ConnectionSupport
                        | CombatLabEncounter::ConnectionReward
                        | CombatLabEncounter::ConnectionApproach
                        | CombatLabEncounter::ConnectionMeeting
                )
            })
        {
            state.combat_lab.next_encounter = CombatLabEncounter::ALL
                .iter()
                .position(|encounter| Some(*encounter) == state.combat_lab.current)
                .expect("registered lab");
            load_next_combat_lab_encounter(&mut commands, &mut state, &entities);
        } else if keys.just_pressed(KeyCode::KeyT) {
            let next = match state.items.equipment.equipped().map(|item| item.kind) {
                None => Some(ItemKind::UsedTampon),
                Some(ItemKind::UsedTampon) => Some(ItemKind::SpikedDrink),
                Some(ItemKind::SpikedDrink) => Some(ItemKind::FoundInMomsDrawer),
                Some(ItemKind::FoundInMomsDrawer) => None,
            };
            state.items.equipment = Equipment::default();
            if let Some(kind) = next {
                state.items.equipment.equip(item::ItemInstance::new(kind));
            }
        }
        if matches!(
            state.combat_lab.current,
            Some(CombatLabEncounter::Volunteer(_))
        ) && state.run.phase == RunPhase::BossReflection
        {
            let choice = if keys.just_pressed(KeyCode::Digit1) {
                Some(BossReflectionChoice::HideBehindHobby)
            } else if keys.just_pressed(KeyCode::Digit2) {
                Some(BossReflectionChoice::AdmitNeed)
            } else {
                None
            };
            if let Some(choice) = choice {
                state.run.resolve_boss_reflection(choice);
            }
        }
        return;
    }
    if *state.screen == GameScreen::Gameplay
        && matches!(
            state.run.phase,
            RunPhase::Playing | RunPhase::ConnectionCenter
        )
        && keys.just_pressed(KeyCode::Escape)
    {
        *state.screen = GameScreen::Paused;
        state.audio.emit(AudioCue::MenuConfirm, 0x0a05e);
        state.menu.input_lock_remaining = 0.15;
        return;
    }
    if *state.screen == GameScreen::Settings {
        update_settings_menu(&keys, &mut state);
        return;
    }
    if *state.screen == GameScreen::Paused {
        if keys.just_pressed(KeyCode::Escape) {
            *state.screen = GameScreen::Gameplay;
            state.audio.emit(AudioCue::MenuConfirm, 0x0a05f);
            state.menu.input_lock_remaining = 0.15;
        } else if keys.just_pressed(KeyCode::KeyT) {
            restore_latest_checkpoint(&mut commands, &mut state, &entities);
            *state.screen = GameScreen::Title;
            state.audio.emit(AudioCue::MenuConfirm, 0x07171e);
            state.menu.input_lock_remaining = 0.15;
        } else {
            let previous_selection = state.menu.pause_selection;
            update_ternary_selection(&keys, &mut state.menu.pause_selection);
            if state.menu.pause_selection != previous_selection {
                state
                    .audio
                    .emit(AudioCue::MenuMove, state.menu.pause_selection as u32);
            }
            if state.menu.input_lock_remaining <= 0.0 && keys.just_pressed(KeyCode::Enter) {
                state
                    .audio
                    .emit(AudioCue::MenuConfirm, state.menu.pause_selection as u32);
                match state.menu.pause_selection {
                    0 => *state.screen = GameScreen::Gameplay,
                    1 => {
                        state.menu.settings_return = SettingsReturn::Paused;
                        *state.screen = GameScreen::Settings;
                    }
                    _ => {
                        restore_latest_checkpoint(&mut commands, &mut state, &entities);
                        *state.screen = GameScreen::Title;
                    }
                }
                state.menu.input_lock_remaining = 0.15;
            }
        }
        return;
    }
    if *state.screen == GameScreen::Title {
        if keys.just_pressed(KeyCode::F10) {
            state.combat_lab.next_encounter = CombatLabEncounter::ALL
                .iter()
                .position(|encounter| *encounter == CombatLabEncounter::EnvironmentLobby)
                .expect("environment preview registered");
            enter_combat_lab(&mut commands, &mut state, &entities);
            return;
        }
        if keys.just_pressed(KeyCode::F12) {
            enter_combat_lab(&mut commands, &mut state, &entities);
            return;
        }
        if keys.just_pressed(KeyCode::F11) {
            let preview = CutsceneId::preview_at(state.menu.cutscene_preview_index);
            state.menu.cutscene_preview_index =
                (state.menu.cutscene_preview_index + 1) % CutsceneId::preview_count();
            state.cutscenes.preview(preview);
            *state.screen = GameScreen::Cutscene;
            state.audio.emit(AudioCue::MenuConfirm, 0xc075ce4e);
            return;
        }
        let previous_selection = state.menu.title_selection;
        update_title_selection(
            &keys,
            &mut state.menu,
            state.save.has_continue,
            state.save.last_seed,
        );
        if state.menu.title_selection != previous_selection {
            let seed = state.menu.title_selection as u32;
            state.audio.emit(AudioCue::MenuMove, seed);
        }
        if state.menu.input_lock_remaining > 0.0 || !keys.just_pressed(KeyCode::Enter) {
            return;
        }
        state
            .audio
            .emit(AudioCue::MenuConfirm, state.menu.title_selection as u32);
        match title_choice(state.menu.title_selection) {
            TitleChoice::Continue if state.save.has_continue => {
                *state.screen = GameScreen::Gameplay;
            }
            TitleChoice::NewRun => {
                start_new_run(&mut commands, &mut state, &entities, fresh_seed());
            }
            TitleChoice::RetrySeed => {
                if let Some(seed) = state.save.last_seed {
                    start_new_run(&mut commands, &mut state, &entities, seed);
                }
            }
            TitleChoice::Settings => {
                state.menu.settings_return = SettingsReturn::Title;
                *state.screen = GameScreen::Settings;
            }
            TitleChoice::Quit => {
                exits.write(AppExit::Success);
            }
            TitleChoice::Continue => {}
        }
        state.menu.input_lock_remaining = 0.15;
        return;
    }

    if state.menu.input_lock_remaining > 0.0 {
        return;
    }
    match state.run.phase {
        RunPhase::BossReflection => {
            let previous_selection = state.menu.reflection_selection;
            update_binary_selection(&keys, &mut state.menu.reflection_selection);
            if state.menu.reflection_selection != previous_selection {
                state
                    .audio
                    .emit(AudioCue::MenuMove, state.menu.reflection_selection as u32);
            }
            if state.companion.enabled && keys.just_pressed(KeyCode::KeyG) {
                if let Some(request) = reflection_companion_request(&state.run) {
                    let key = (state.run.root_seed, state.run.floor_number);
                    if state.companion.begin(key, CompanionIntent::Advise, request) {
                        state.audio.emit(AudioCue::MenuConfirm, 0xad11ce);
                    }
                }
                return;
            }
            if state.companion.enabled && keys.just_pressed(KeyCode::KeyC) {
                if let Some(advice) = state.companion.available_advice().cloned() {
                    if state
                        .run
                        .resolve_boss_reflection(companion_run_choice(advice.choice))
                    {
                        state.checkpoint.active();
                        state.audio.emit(AudioCue::MenuConfirm, 0xc0de);
                        state.companion.show_applied(advice);
                    }
                } else if let Some(request) = reflection_companion_request(&state.run) {
                    let key = (state.run.root_seed, state.run.floor_number);
                    if state
                        .companion
                        .begin(key, CompanionIntent::Delegate, request)
                    {
                        state.audio.emit(AudioCue::MenuConfirm, 0xde1e6a7e);
                    }
                }
                return;
            }
            if !keys.just_pressed(KeyCode::Enter) {
                return;
            }
            state.companion.cancel_pending();
            let choice = if state.menu.reflection_selection == 0 {
                BossReflectionChoice::HideBehindHobby
            } else {
                BossReflectionChoice::AdmitNeed
            };
            if state.run.resolve_boss_reflection(choice) {
                state.audio.emit(
                    AudioCue::MenuConfirm,
                    state.menu.reflection_selection as u32,
                );
                state.checkpoint.active();
            }
            state.menu.input_lock_remaining = 0.15;
        }
        RunPhase::ExtractionDecision => {
            let previous_selection = state.menu.extraction_selection;
            update_binary_selection(&keys, &mut state.menu.extraction_selection);
            if state.menu.extraction_selection != previous_selection {
                state
                    .audio
                    .emit(AudioCue::MenuMove, state.menu.extraction_selection as u32);
            }
            if !keys.just_pressed(KeyCode::Enter) {
                return;
            }
            if state.menu.extraction_selection == 0 {
                let ending = extraction_epilogue(
                    state.run.reflection.avoidance,
                    state.run.reflection.vulnerability,
                )
                .ending;
                if state.run.extract() {
                    state.audio.emit(AudioCue::Extract, state.run.floor_number);
                    state.checkpoint.tombstone(state.run.root_seed);
                    state.cutscenes.play(extraction_cutscene_id(ending));
                    *state.screen = GameScreen::Cutscene;
                }
            } else {
                state.audio.emit(AudioCue::Descend, state.run.floor_number);
                descend_to_next_floor(&mut commands, &mut state, &entities);
            }
            state.menu.input_lock_remaining = 0.15;
        }
        RunPhase::Extracted | RunPhase::Defeated => {
            let previous_selection = state.menu.terminal_selection;
            update_ternary_selection(&keys, &mut state.menu.terminal_selection);
            if state.menu.terminal_selection != previous_selection {
                state
                    .audio
                    .emit(AudioCue::MenuMove, state.menu.terminal_selection as u32);
            }
            if !keys.just_pressed(KeyCode::Enter) {
                return;
            }
            state
                .audio
                .emit(AudioCue::MenuConfirm, state.menu.terminal_selection as u32);
            match state.menu.terminal_selection {
                0 => {
                    let seed = state.run.root_seed;
                    start_new_run(&mut commands, &mut state, &entities, seed);
                }
                1 => start_new_run(&mut commands, &mut state, &entities, fresh_seed()),
                _ => *state.screen = GameScreen::Title,
            }
            state.menu.input_lock_remaining = 0.15;
        }
        RunPhase::Playing | RunPhase::ConnectionCenter => {}
    }
}

fn title_choice(selection: usize) -> TitleChoice {
    match selection % 5 {
        0 => TitleChoice::Continue,
        1 => TitleChoice::NewRun,
        2 => TitleChoice::RetrySeed,
        3 => TitleChoice::Settings,
        _ => TitleChoice::Quit,
    }
}

const fn extraction_cutscene_id(ending: ExtractionEnding) -> CutsceneId {
    match ending {
        ExtractionEnding::Admission => CutsceneId::ExtractionAdmission,
        ExtractionEnding::HobbyShapedInvitation => CutsceneId::ExtractionHobbyInvitation,
        ExtractionEnding::UnfinishedDraft => CutsceneId::ExtractionUnfinishedDraft,
    }
}

fn update_title_selection(
    keys: &ButtonInput<KeyCode>,
    menu: &mut RunMenu,
    has_continue: bool,
    last_seed: Option<u64>,
) {
    let direction = selection_direction(keys);
    if direction == 0 {
        return;
    }
    for _ in 0..5 {
        menu.title_selection = wrap_selection(menu.title_selection, direction, 5);
        let enabled = match title_choice(menu.title_selection) {
            TitleChoice::Continue => has_continue,
            TitleChoice::RetrySeed => last_seed.is_some(),
            TitleChoice::NewRun | TitleChoice::Settings | TitleChoice::Quit => true,
        };
        if enabled {
            break;
        }
    }
}

fn update_settings_menu(keys: &ButtonInput<KeyCode>, state: &mut RunMenuState) {
    if keys.just_pressed(KeyCode::Escape) {
        close_settings(state);
        return;
    }
    let previous_selection = state.menu.settings_selection;
    let direction = selection_direction(keys);
    if direction != 0 {
        state.menu.settings_selection = wrap_selection(
            state.menu.settings_selection,
            direction,
            SETTINGS_OPTION_COUNT,
        );
    }
    if state.menu.settings_selection != previous_selection {
        state
            .audio
            .emit(AudioCue::MenuMove, state.menu.settings_selection as u32);
    }
    let adjustment = if keys.just_pressed(KeyCode::ArrowLeft) || keys.just_pressed(KeyCode::KeyA) {
        -1
    } else if keys.just_pressed(KeyCode::ArrowRight) || keys.just_pressed(KeyCode::KeyD) {
        1
    } else {
        0
    };
    if adjustment != 0 {
        adjust_setting(state, adjustment);
        state
            .audio
            .emit(AudioCue::MenuMove, state.menu.settings_selection as u32);
    }
    if state.menu.input_lock_remaining > 0.0 || !keys.just_pressed(KeyCode::Enter) {
        return;
    }
    match state.menu.settings_selection {
        3 => state.audio_settings.muted = !state.audio_settings.muted,
        6 => state.accessibility.flashes_enabled = !state.accessibility.flashes_enabled,
        8 => toggle_companion(&mut state.companion),
        9 => {
            close_settings(state);
            return;
        }
        _ => adjust_setting(state, 1),
    }
    state
        .audio
        .emit(AudioCue::MenuConfirm, state.menu.settings_selection as u32);
    state.menu.input_lock_remaining = 0.12;
}

const SETTINGS_OPTION_COUNT: usize = 10;

fn adjust_setting(state: &mut RunMenuState, direction: i32) {
    match state.menu.settings_selection {
        0 => adjust_volume(&mut state.audio_settings.master_volume, direction),
        1 => adjust_volume(&mut state.audio_settings.effects_volume, direction),
        2 => adjust_volume(&mut state.audio_settings.music_volume, direction),
        3 => state.audio_settings.muted = !state.audio_settings.muted,
        4 => cycle_percentage(
            &mut state.accessibility.screen_shake_percent,
            direction,
            &[0, 50, 100],
        ),
        5 => cycle_percentage(
            &mut state.accessibility.hit_stop_percent,
            direction,
            &[0, 50, 100],
        ),
        6 => state.accessibility.flashes_enabled = !state.accessibility.flashes_enabled,
        7 => cycle_percentage(
            &mut state.accessibility.telegraph_percent,
            direction,
            &[50, 75, 100],
        ),
        8 => toggle_companion(&mut state.companion),
        _ => {}
    }
}

fn toggle_companion(companion: &mut CompanionRuntime) {
    companion.enabled = !companion.enabled;
    if !companion.enabled {
        companion.reset();
    }
}

fn adjust_volume(volume: &mut f32, direction: i32) {
    *volume = (*volume + direction as f32 * 0.1).clamp(0.0, 1.0);
}

fn cycle_percentage(value: &mut u8, direction: i32, choices: &[u8]) {
    let current = choices
        .iter()
        .position(|choice| choice == value)
        .unwrap_or(0);
    *value = choices[wrap_selection(current, direction, choices.len())];
}

fn close_settings(state: &mut RunMenuState) {
    *state.screen = match state.menu.settings_return {
        SettingsReturn::Title => GameScreen::Title,
        SettingsReturn::Paused => GameScreen::Paused,
    };
    state.audio.emit(AudioCue::MenuConfirm, 0x5e7716);
    state.menu.input_lock_remaining = 0.15;
}

fn update_binary_selection(keys: &ButtonInput<KeyCode>, selection: &mut usize) {
    let direction = selection_direction(keys);
    if direction != 0 {
        *selection = wrap_selection(*selection, direction, 2);
    }
}

fn update_ternary_selection(keys: &ButtonInput<KeyCode>, selection: &mut usize) {
    let direction = selection_direction(keys);
    if direction != 0 {
        *selection = wrap_selection(*selection, direction, 3);
    }
}

fn selection_direction(keys: &ButtonInput<KeyCode>) -> i32 {
    if keys.just_pressed(KeyCode::ArrowUp) || keys.just_pressed(KeyCode::KeyW) {
        -1
    } else if keys.just_pressed(KeyCode::ArrowDown) || keys.just_pressed(KeyCode::KeyS) {
        1
    } else {
        0
    }
}

fn wrap_selection(current: usize, direction: i32, length: usize) -> usize {
    usize::try_from((current as i32 + direction).rem_euclid(length as i32))
        .expect("wrapped selection is nonnegative")
}

fn enter_combat_lab(commands: &mut Commands, state: &mut RunMenuState, entities: &FloorEntities) {
    let Ok((player, transform)) = state.players.single() else {
        return;
    };
    state.combat_lab.snapshot = Some(CombatLabSnapshot {
        connection: state.connection.clone(),
        observation: state.observation.clone(),
        trainer: state.trainer.clone(),
        gratitude: state.gratitude.clone(),
        conveyor: state.conveyor.clone(),
        run: state.run.0.clone(),
        items: state.items.clone(),
        round: *state.round,
        player: player.clone(),
        transform: *transform,
        checkpoint: state.checkpoint.clone(),
    });
    *state.checkpoint = CheckpointRequest::default();
    load_next_combat_lab_encounter(commands, state, entities);
}

fn load_next_combat_lab_encounter(
    commands: &mut Commands,
    state: &mut RunMenuState,
    entities: &FloorEntities,
) {
    despawn_floor_entities(commands, entities);
    let encounter = state.combat_lab.take_next();
    state.audio.clear_center();
    state.connection.reset();
    state.observation.reset();
    state.trainer.reset();
    state.gratitude.reset();
    *state.conveyor = default();
    state.run.0 = RunSession::new(COMBAT_LAB_SEED, None);
    if matches!(encounter, CombatLabEncounter::Volunteer(_)) {
        state.run.phase = RunPhase::ExtractionDecision;
        state.run.descend(None);
    }
    if let Ok((mut player, _)) = state.players.single_mut() {
        player.base_max_health = PLAYER_MAX_HEALTH;
    }
    if encounter != CombatLabEncounter::Volunteer(volunteer::Room::Arrival) {
        *state.run.map.current_mut() = encounter.room();
    }
    if encounter == CombatLabEncounter::Volunteer(volunteer::Room::Boss)
        && matches!(
            *state.volunteer_preview,
            volunteer::Preview::Reflection | volunteer::Preview::Handoff
        )
    {
        state.run.defeat_current_enemy(0);
        if *state.volunteer_preview == volunteer::Preview::Handoff {
            state
                .run
                .resolve_boss_reflection(BossReflectionChoice::AdmitNeed);
        }
    }
    state.run.connection = match encounter {
        CombatLabEncounter::ConnectionFull => Some(connection::ConnectionStage::Reception),
        CombatLabEncounter::ConnectionPreparation => Some(connection::ConnectionStage::Preparation),
        CombatLabEncounter::ConnectionGate => Some(connection::ConnectionStage::Readiness),
        CombatLabEncounter::ConnectionReward => Some(connection::ConnectionStage::DetourReward),
        CombatLabEncounter::ConnectionApproach => Some(connection::ConnectionStage::Approach),
        CombatLabEncounter::ConnectionMeeting => Some(connection::ConnectionStage::Meeting),
        CombatLabEncounter::AutomaticTarget | CombatLabEncounter::AutomaticFight => {
            Some(connection::ConnectionStage::Diverted)
        }
        CombatLabEncounter::ConnectionDetour => Some(connection::ConnectionStage::Detour),
        CombatLabEncounter::ConnectionSupport | CombatLabEncounter::ConnectionProtection => {
            Some(connection::ConnectionStage::Support)
        }
        _ => None,
    };
    if let Some(stage) = state.run.connection {
        connection::prepare_preview(&mut state.run, stage);
        if let Some(beat) = state.showcase.active(&state.combat_lab) {
            use center_spectacle::Showcase;
            match beat {
                Showcase::Consumed => state.run.protective_charge = false,
                Showcase::InspectionOne => state.run.connection_progress.inspections = 1,
                Showcase::InspectionTwo => state.run.connection_progress.inspections = 2,
                Showcase::InspectionThree => state.run.connection_progress.inspections = 3,
                _ => {}
            }
        }
        if encounter == CombatLabEncounter::ConnectionProtection {
            state.run.protective_charge = true;
            state.run.connection_progress.defeated[2] = 2;
        }
    }
    state.items.equipment = Equipment::default();
    state.items.inspect_open = false;
    reset_player_for_floor(
        &mut state.players,
        &state.items.equipment,
        PLAYER_MAX_HEALTH,
        false,
    );
    if state.run.map.current().pod.is_some() {
        state.run.tokens = match encounter {
            CombatLabEncounter::EmptyWallet => 0,
            CombatLabEncounter::FullWallet => 3,
            _ => 1,
        };
        if let Ok((mut player, mut transform)) = state.players.single_mut() {
            transform.translation = (pod_scene::POD_POSITION + Vec2::new(100.0, 0.0)).extend(1.0);
            if encounter == CombatLabEncounter::RecoveryPod {
                player.health = 3;
            }
        }
    }
    if let Some(placement) = state.run.map.current().trainer
        && let Ok((_, mut transform)) = state.players.single_mut()
    {
        transform.translation = placement.panel().extend(1.0);
    }
    *state.round = CombatRound::default();
    *state.checkpoint = CheckpointRequest::default();
    state.feedback.pending.clear();
    state.companion.reset();
    state.dialogue.director.reset_runtime();
    spawn_room_obstacles(commands, state.run.map.current().template);
    spawn_room_encounter(commands, state.run.map.current(), &state.character_visuals);
    if encounter == CombatLabEncounter::Volunteer(volunteer::Room::Arrival) {
        spawn_doors(commands, &state.run.map);
    }
    *state.screen = GameScreen::Gameplay;
    state.menu.input_lock_remaining = 0.15;
}

fn exit_combat_lab(commands: &mut Commands, state: &mut RunMenuState, entities: &FloorEntities) {
    let Some(snapshot) = state.combat_lab.snapshot.take() else {
        return;
    };
    despawn_floor_entities(commands, entities);
    state.combat_lab.current = None;
    state.audio.clear_center();
    *state.gratitude = snapshot.gratitude;
    *state.conveyor = snapshot.conveyor;
    *state.trainer = snapshot.trainer;
    *state.observation = snapshot.observation;
    *state.connection = snapshot.connection;
    state.run.0 = snapshot.run;
    *state.items = snapshot.items;
    *state.round = snapshot.round;
    *state.checkpoint = snapshot.checkpoint;
    if let Ok((mut player, mut transform)) = state.players.single_mut() {
        *player = snapshot.player;
        *transform = snapshot.transform;
    }
    state.feedback.pending.clear();
    state.companion.reset();
    state.dialogue.director.reset_runtime();
    spawn_current_floor(
        commands,
        &state.run,
        &state.visuals,
        &state.character_visuals,
    );
    *state.screen = GameScreen::Title;
    state.menu.input_lock_remaining = 0.15;
}

fn start_new_run(
    commands: &mut Commands,
    state: &mut RunMenuState,
    entities: &FloorEntities,
    seed: u64,
) {
    state.connection.reset();
    state.observation.reset();
    state.trainer.reset();
    state.gratitude.reset();
    despawn_floor_entities(commands, entities);
    state.items.equipment = Equipment::default();
    state.items.inspect_open = false;
    state.run.0 = RunSession::new(seed, state.save.profile.starter);
    state.run.upgrades = state.save.profile.upgrades;
    if let Some(kind) = state.save.profile.starter {
        state.items.equipment.equip(item::ItemInstance::new(kind));
    }
    if let Ok((mut player, _)) = state.players.single_mut() {
        player.base_max_health = state.run.upgrades.max_health();
    }
    reset_player_for_floor(
        &mut state.players,
        &state.items.equipment,
        state.run.upgrades.max_health(),
        false,
    );
    *state.round = CombatRound::default();
    state.menu.reflection_selection = 0;
    state.feedback.pending.clear();
    state.companion.reset();
    state.dialogue.director.reset_runtime();
    state.cutscenes.play(CutsceneId::OpeningPhone);
    spawn_current_floor(
        commands,
        &state.run,
        &state.visuals,
        &state.character_visuals,
    );
    state.save.last_seed = Some(seed);
    state.save.has_continue = true;
    state.checkpoint.active();
    *state.screen = GameScreen::Cutscene;
}

fn descend_to_next_floor(
    commands: &mut Commands,
    state: &mut RunMenuState,
    entities: &FloorEntities,
) {
    despawn_floor_entities(commands, entities);
    let equipped = state.items.equipment.equipped().map(|item| item.kind);
    if !state.run.descend(equipped) {
        return;
    }
    let room_event = state.items.equipment.on_room_entered(true);
    let current_health = state
        .players
        .single()
        .map_or(PLAYER_MAX_HEALTH, |(player, _)| player.health);
    let max_health = state
        .run
        .upgrades
        .max_health()
        .saturating_sub(state.items.equipment.effects().max_health_penalty);
    reset_player_for_floor(
        &mut state.players,
        &state.items.equipment,
        floor_recovery_health(current_health, max_health),
        room_event.fell_asleep,
    );
    *state.round = CombatRound::default();
    state.menu.reflection_selection = 0;
    state.feedback.pending.clear();
    state.companion.reset();
    spawn_current_floor(
        commands,
        &state.run,
        &state.visuals,
        &state.character_visuals,
    );
    state.checkpoint.active();
}

fn floor_recovery_health(current: u8, maximum: u8) -> u8 {
    current.saturating_add(2).min(maximum)
}

fn restore_latest_checkpoint(
    commands: &mut Commands,
    state: &mut RunMenuState,
    entities: &FloorEntities,
) {
    state.connection.reset();
    state.observation.reset();
    state.trainer.reset();
    state.gratitude.reset();
    match state.save.journal.load() {
        Ok(Some(loaded)) => {
            state.save.generation = loaded.generation;
            state.save.last_seed = Some(loaded.record.last_seed());
            if let SaveRecord::Active(checkpoint) = loaded.record {
                despawn_floor_entities(commands, entities);
                state.run.0 = checkpoint.run;
                state.save.profile = loaded.profile;
                if let Ok((mut player, _)) = state.players.single_mut() {
                    player.base_max_health = state.run.upgrades.max_health();
                }
                state.items.equipment = checkpoint.equipment;
                reset_player_for_floor(
                    &mut state.players,
                    &state.items.equipment,
                    checkpoint.player_health,
                    false,
                );
                if let Ok((_, mut transform)) = state.players.single_mut() {
                    transform.translation = Vec2::new(
                        f32::from(checkpoint.player_position[0]),
                        f32::from(checkpoint.player_position[1]),
                    )
                    .extend(1.0);
                }
                *state.round = CombatRound {
                    item_prompt_visible: state.run.map.current().cleared
                        && state.run.map.current().item_reward.is_some(),
                };
                state.feedback.pending.clear();
                state.companion.reset();
                spawn_current_floor(
                    commands,
                    &state.run,
                    &state.visuals,
                    &state.character_visuals,
                );
                state.save.has_continue = true;
            }
        }
        Ok(None) => state.save.has_continue = false,
        Err(error) => {
            state.save.error = Some(error.to_string());
            state.save.has_continue = false;
        }
    }
}

fn reset_player_for_floor(
    players: &mut Query<(&mut Player, &mut Transform)>,
    equipment: &Equipment,
    health: u8,
    sleeping: bool,
) {
    if let Ok((mut player, mut transform)) = players.single_mut() {
        apply_item_health(&mut player, equipment);
        player.health = health.min(player.max_health);
        player.invulnerability_remaining = 0.0;
        player.knockback = Vec2::ZERO;
        player.dash_remaining = 0.0;
        player.dash_cooldown_remaining = 0.0;
        player.attack_cooldown_remaining = 0.0;
        player.sleep_remaining = if sleeping { SLEEP_DURATION } else { 0.0 };
        player.aim_sway_intensity = 0.0;
        transform.translation = PLAYER_START.extend(1.0);
    }
}

fn despawn_floor_entities(commands: &mut Commands, entities: &FloorEntities) {
    for entity in entities
        .enemies
        .iter()
        .chain(entities.projectiles.iter())
        .chain(entities.enemy_projectiles.iter())
        .chain(entities.pickups.iter())
        .chain(entities.doors.iter())
        .chain(entities.obstacles.iter())
        .chain(entities.map_tiles.iter())
        .chain(entities.feedback.iter())
        .chain(entities.landmarks.iter())
        .chain(entities.center_audio.iter())
        .chain(entities.assignments.iter())
    {
        commands.entity(entity).despawn();
    }
}

fn spawn_current_floor(
    commands: &mut Commands,
    run: &RunSession,
    visuals: &ItemVisualLibrary,
    character_visuals: &CharacterVisualLibrary,
) {
    if let Some(stage) = run.connection {
        connection::spawn_layout(commands, stage);
        connection::spawn_encounter(commands, run, character_visuals);
        return;
    }
    let map = &run.map;
    spawn_map_tiles(commands, map);
    spawn_doors(commands, map);
    spawn_room_obstacles(commands, map.current().template);
    spawn_room_landmark(commands, run);
    if !map.current().cleared {
        spawn_room_encounter(commands, map.current(), character_visuals);
    } else if let Some(item) = map.current().item_reward.as_ref() {
        spawn_item_pickup(
            commands,
            visuals,
            item.kind,
            room_reward_position(map.current()),
        );
    }
}

fn fresh_seed() -> u64 {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    duration.as_secs() ^ u64::from(duration.subsec_nanos()).rotate_left(32)
}

fn persist_requested_checkpoint(
    mut request: ResMut<CheckpointRequest>,
    mut save: ResMut<SaveRuntime>,
    mut run: ResMut<RunWorld>,
    items: Res<PlayerItems>,
    combat_lab: Res<CombatLab>,
    players: Query<(&Player, &Transform)>,
) {
    if combat_lab.is_active() {
        *request = CheckpointRequest::default();
        return;
    }
    let mut profile = save.profile.clone();
    profile.credits = profile
        .credits
        .saturating_add(run.earned_credits.saturating_sub(run.banked_credits));
    let mut snapshot = run.0.clone();
    snapshot.banked_credits = snapshot.earned_credits;
    let record = if let Some(last_seed) = request.tombstone_seed.take() {
        Some(SaveRecord::Inactive { last_seed })
    } else if request.active {
        request.active = false;
        let Ok((player, transform)) = players.single() else {
            return;
        };
        Some(SaveRecord::Active(RunCheckpoint {
            run: snapshot,
            equipment: items.equipment.clone(),
            player_health: player.health,
            player_position: [
                transform.translation.x.round() as i16,
                transform.translation.y.round() as i16,
            ],
        }))
    } else {
        None
    };
    let Some(record) = record else {
        return;
    };
    match save.journal.store_with_profile(&record, &profile) {
        Ok(generation) => {
            save.profile = profile;
            run.banked_credits = run.earned_credits;
            save.generation = generation;
            save.last_seed = Some(record.last_seed());
            save.has_continue = matches!(record, SaveRecord::Active(_));
            save.error = None;
        }
        Err(error) => save.error = Some(error.to_string()),
    }
}

fn persist_preferences(
    audio: Res<AudioSettings>,
    accessibility: Res<AccessibilitySettings>,
    companion: Res<CompanionRuntime>,
    mut runtime: ResMut<PreferenceRuntime>,
) {
    let preferences = Preferences {
        muted: audio.muted,
        master_percent: volume_percent(audio.master_volume),
        effects_percent: volume_percent(audio.effects_volume),
        music_percent: volume_percent(audio.music_volume),
        screen_shake_percent: accessibility.screen_shake_percent,
        hit_stop_percent: accessibility.hit_stop_percent,
        flashes_enabled: accessibility.flashes_enabled,
        telegraph_percent: accessibility.telegraph_percent,
        companion_enabled: companion.enabled,
    };
    if preferences == runtime.last_attempted {
        return;
    }
    runtime.last_attempted = preferences.clone();
    match runtime.store.store(&preferences) {
        Ok(generation) => {
            runtime.generation = generation;
            runtime.error = None;
        }
        Err(error) => runtime.error = Some(error.to_string()),
    }
}

fn volume_percent(volume: f32) -> u8 {
    (volume.clamp(0.0, 1.0) * 100.0).round() as u8
}

fn track_floor_time(time: Res<Time>, mut run: ResMut<RunWorld>) {
    if matches!(run.phase, RunPhase::Playing | RunPhase::ConnectionCenter) {
        let millis = u64::try_from(time.delta().as_millis()).unwrap_or(u64::MAX);
        run.add_elapsed_millis(millis);
    }
}

fn move_player(
    gratitude: Res<gratitude::GratitudeClock>,
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    tuning: Res<FeelTuning>,
    run: Res<RunWorld>,
    mut players: Query<(&mut Player, &mut Transform)>,
    obstacles: Query<&RoomObstacle>,
) {
    if !matches!(run.phase, RunPhase::Playing | RunPhase::ConnectionCenter) {
        return;
    }
    let Ok((mut player, mut transform)) = players.single_mut() else {
        return;
    };
    let delta = time.delta_secs();
    player.dash_remaining = (player.dash_remaining - delta).max(0.0);
    player.dash_cooldown_remaining = (player.dash_cooldown_remaining - delta).max(0.0);
    player.attack_cooldown_remaining = (player.attack_cooldown_remaining - delta).max(0.0);
    player.invulnerability_remaining = (player.invulnerability_remaining - delta).max(0.0);
    player.sleep_remaining = (player.sleep_remaining - delta).max(0.0);
    if player.sleep_remaining > 0.0 {
        player.knockback = Vec2::ZERO;
        player.dash_remaining = 0.0;
        return;
    }

    let direction = movement_direction(&keys);
    if keys.just_pressed(KeyCode::Space)
        && player.dash_cooldown_remaining <= 0.0
        && direction != Vec2::ZERO
    {
        player.dash_direction = direction;
        player.dash_remaining = tuning.dash_duration;
        player.dash_cooldown_remaining = tuning.dash_cooldown;
    }

    let (direction, speed) = if player.dash_remaining > 0.0 {
        (
            player.dash_direction,
            tuning.player_speed * tuning.dash_multiplier,
        )
    } else {
        (direction, tuning.player_speed)
    };
    let movement = direction
        * speed
        * if run.upgrades.movement { 1.05 } else { 1.0 }
        * delta
        * gratitude.movement_factor(
            &run,
            transform.translation.truncate(),
            player.dash_remaining > 0.0,
        )
        + player.knockback * delta;
    let obstacle_values = obstacles.iter().copied().collect::<Vec<_>>();
    transform.translation = move_around_obstacles(
        transform.translation.truncate(),
        movement,
        PLAYER_SIZE,
        &obstacle_values,
    )
    .extend(transform.translation.z);
    player.knockback *= (-10.0 * delta).exp();
}

fn move_around_obstacles(
    current: Vec2,
    movement: Vec2,
    entity_size: Vec2,
    obstacles: &[RoomObstacle],
) -> Vec2 {
    let mut position = current;
    let candidate_x =
        bounded_entity_position(Vec2::new(current.x + movement.x, current.y), entity_size);
    if !obstacles
        .iter()
        .any(|obstacle| entity_overlaps(candidate_x, entity_size, *obstacle))
    {
        position.x = candidate_x.x;
    }
    let candidate_y =
        bounded_entity_position(Vec2::new(position.x, current.y + movement.y), entity_size);
    if !obstacles
        .iter()
        .any(|obstacle| entity_overlaps(candidate_y, entity_size, *obstacle))
    {
        position.y = candidate_y.y;
    }
    position
}

fn bounded_entity_position(position: Vec2, entity_size: Vec2) -> Vec2 {
    Vec2::new(
        position.x.clamp(
            -ROOM_HALF_SIZE.x + entity_size.x / 2.0,
            ROOM_HALF_SIZE.x - entity_size.x / 2.0,
        ),
        position.y.clamp(
            -ROOM_HALF_SIZE.y + entity_size.y / 2.0,
            ROOM_HALF_SIZE.y - entity_size.y / 2.0,
        ),
    )
}

fn entity_overlaps(position: Vec2, entity_size: Vec2, obstacle: RoomObstacle) -> bool {
    overlaps(position, entity_size, obstacle.center, obstacle.size)
}

fn room_boundary_impact_position(position: Vec2) -> Option<Vec2> {
    (position.x.abs() > ROOM_HALF_SIZE.x || position.y.abs() > ROOM_HALF_SIZE.y).then(|| {
        Vec2::new(
            position.x.clamp(-ROOM_HALF_SIZE.x, ROOM_HALF_SIZE.x),
            position.y.clamp(-ROOM_HALF_SIZE.y, ROOM_HALF_SIZE.y),
        )
    })
}

fn movement_direction(keys: &ButtonInput<KeyCode>) -> Vec2 {
    let horizontal = axis(keys.pressed(KeyCode::KeyA), keys.pressed(KeyCode::KeyD));
    let vertical = axis(keys.pressed(KeyCode::KeyS), keys.pressed(KeyCode::KeyW));
    Vec2::new(horizontal, vertical).normalize_or_zero()
}

const fn axis(negative: bool, positive: bool) -> f32 {
    match (negative, positive) {
        (true, false) => -1.0,
        (false, true) => 1.0,
        _ => 0.0,
    }
}

fn aim_player(
    time: Res<Time>,
    buttons: Res<ButtonInput<MouseButton>>,
    items: Res<PlayerItems>,
    review: Option<Res<volunteer_review::Review>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<(&mut Player, &mut Transform)>,
) {
    let (Ok(window), Ok((mut player, mut transform))) = (windows.single(), players.single_mut())
    else {
        return;
    };
    if player.sleep_remaining > 0.0 {
        return;
    }
    let Some(cursor_world) = review.and_then(|review| review.aim()).or_else(|| {
        window
            .cursor_position()
            .map(|cursor| cursor_to_world(cursor, window.size()))
    }) else {
        return;
    };
    let direction = cursor_world - transform.translation.truncate();
    if direction.length_squared() > 0.01 {
        let delta = time.delta_secs();
        let target_intensity = if buttons.pressed(MouseButton::Left) {
            1.0
        } else {
            0.0
        };
        let adjustment_rate = if target_intensity > player.aim_sway_intensity {
            2.2
        } else {
            3.2
        };
        player.aim_sway_intensity += (target_intensity - player.aim_sway_intensity)
            .clamp(-adjustment_rate * delta, adjustment_rate * delta);
        player.aim_sway_phase += delta * 5.0;
        let sway = player.aim_sway_phase.sin()
            * player.aim_sway_intensity
            * items.equipment.effects().maximum_aim_sway_radians;
        transform.rotation = Quat::from_rotation_z(direction.to_angle() + sway);
    }
}

fn fire_projectiles(
    mut commands: Commands,
    buttons: Res<ButtonInput<MouseButton>>,
    tuning: Res<FeelTuning>,
    mut items: ResMut<PlayerItems>,
    run: Res<RunWorld>,
    mut audio: ResMut<AudioCueQueue>,
    mut players: Query<(&mut Player, &Transform)>,
) {
    if !run.combat_active() {
        return;
    }
    let Ok((mut player, transform)) = players.single_mut() else {
        return;
    };
    if player.sleep_remaining > 0.0
        || !buttons.pressed(MouseButton::Left)
        || player.attack_cooldown_remaining > 0.0
    {
        return;
    }
    let effects = items.equipment.effects();
    let direction = transform.rotation * Vec3::X;
    let origin = transform.translation + direction * 28.0;
    commands.spawn((
        Sprite::from_color(Color::srgb(1.0, 0.86, 0.3), PROJECTILE_SIZE),
        Transform {
            translation: origin,
            rotation: transform.rotation,
            ..default()
        },
        Projectile {
            velocity: direction.truncate()
                * tuning.projectile_speed
                * effects.projectile_speed_multiplier,
            remaining_seconds: 1.5,
            ricochets: effects.ricochets.min(1),
            pierces: effects.pierces.min(1),
            hit_enemies: [None; 2],
            knockback_multiplier: effects.knockback_multiplier,
        },
    ));
    audio.emit(
        AudioCue::PlayerShot,
        feedback_seed(origin.truncate(), run.stats.shots_hit),
    );
    player.attack_cooldown_remaining =
        1.0 / (tuning.shots_per_second * effects.fire_rate_multiplier);
    items.equipment.on_shot_fired();
}

fn tick_item_state(mut items: ResMut<PlayerItems>) {
    items.equipment.on_fixed_tick();
}

fn move_projectiles(
    mut commands: Commands,
    time: Res<Time>,
    mut feedback: ResMut<CombatFeedbackQueue>,
    mut projectiles: Query<(Entity, &mut Projectile, &mut Transform)>,
    obstacles: Query<&RoomObstacle>,
) {
    let delta = time.delta_secs();
    for (entity, mut projectile, mut transform) in &mut projectiles {
        projectile.remaining_seconds -= delta;
        if projectile.remaining_seconds <= 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let start = transform.translation.truncate();
        let movement = projectile.velocity * delta;
        let mut impact = obstacles
            .iter()
            .filter_map(|obstacle| {
                ballistics::box_impact(
                    start,
                    movement,
                    obstacle.center,
                    obstacle.size * 0.5 + Vec2::splat(7.0),
                )
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        let limit = ROOM_HALF_SIZE - Vec2::splat(7.0);
        for axis in 0..2 {
            if movement[axis].abs() < 0.00001 {
                continue;
            }
            let sign = movement[axis].signum();
            let fraction = (sign * limit[axis] - start[axis]) / movement[axis];
            if (0.0..=1.0).contains(&fraction) && impact.is_none_or(|hit| fraction < hit.0) {
                let mut normal = Vec2::ZERO;
                normal[axis] = -sign;
                impact = Some((fraction, normal));
            }
        }
        if let Some((fraction, normal)) = impact {
            let position = start + movement * fraction;
            feedback.push(CombatFeedback {
                kind: CombatFeedbackKind::WallImpact,
                position,
                direction: -projectile.velocity.normalize_or_zero(),
                palette: FeedbackPalette::Wall,
                seed: feedback_seed(position, 0x51a7),
            });
            if projectile.ricochets > 0 {
                projectile.ricochets -= 1;
                projectile.velocity = ballistics::reflect(projectile.velocity, normal);
                transform.translation = (position + normal * 0.1).extend(transform.translation.z);
                transform.rotation = Quat::from_rotation_z(projectile.velocity.to_angle());
            } else {
                commands.entity(entity).despawn();
            }
        } else {
            transform.translation += movement.extend(0.0);
        }
    }
}

fn move_enemy_projectiles(
    mut commands: Commands,
    time: Res<Time>,
    mut feedback: ResMut<CombatFeedbackQueue>,
    mut projectiles: Query<(Entity, &mut EnemyProjectile, &mut Transform)>,
    obstacles: Query<&RoomObstacle>,
) {
    let delta = time.delta_secs();
    for (entity, mut projectile, mut transform) in &mut projectiles {
        transform.translation += (projectile.velocity * delta).extend(0.0);
        projectile.remaining_seconds -= delta;
        let hit_obstacle = obstacles.iter().any(|obstacle| {
            entity_overlaps(
                transform.translation.truncate(),
                ENEMY_PROJECTILE_SIZE,
                *obstacle,
            )
        });
        let boundary_impact = room_boundary_impact_position(transform.translation.truncate());
        if projectile.remaining_seconds <= 0.0 || boundary_impact.is_some() || hit_obstacle {
            if let Some(position) = hit_obstacle
                .then_some(transform.translation.truncate())
                .or(boundary_impact)
            {
                feedback.push(CombatFeedback {
                    kind: CombatFeedbackKind::WallImpact,
                    position,
                    direction: -projectile.velocity.normalize_or_zero(),
                    palette: FeedbackPalette::Wall,
                    seed: feedback_seed(position, 0xe11e),
                });
            }
            commands.entity(entity).despawn();
        }
    }
}

fn update_enemy(
    gratitude: Res<gratitude::GratitudeClock>,
    mut commands: Commands,
    time: Res<Time<Fixed>>,
    mut state: EnemyUpdateState,
    players: Query<(&Player, &Transform), Without<TestEnemy>>,
    mut enemies: Query<(Entity, &mut TestEnemy, &mut Transform), Without<Player>>,
    obstacles: Query<&RoomObstacle>,
) {
    let Ok((player, player_transform)) = players.single() else {
        return;
    };
    let delta = time.delta_secs();
    let obstacle_values = obstacles.iter().copied().collect::<Vec<_>>();
    let navigation_obstacles = obstacle_values
        .iter()
        .map(|obstacle| NavigationObstacle {
            center: obstacle.center,
            size: obstacle.size,
        })
        .collect::<Vec<_>>();
    let enemy_positions = enemies
        .iter()
        .map(|(_, enemy, transform)| (enemy.encounter_slot, transform.translation.truncate()))
        .collect::<Vec<_>>();
    let clients = enemies
        .iter()
        .filter(|(_, enemy, _)| support::eligible(enemy.brain.archetype()) && enemy.health > 0)
        .map(|(_, enemy, transform)| (enemy.encounter_slot, transform.translation.truncate()))
        .collect::<Vec<_>>();
    for (enemy_entity, mut enemy, mut transform) in &mut enemies {
        let enemy_position = transform.translation.truncate();
        let player_position = if enemy.brain.archetype() == EnemyArchetype::AffirmationDispenser {
            clients
                .iter()
                .min_by(|a, b| {
                    enemy_position
                        .distance_squared(a.1)
                        .total_cmp(&enemy_position.distance_squared(b.1))
                        .then(a.0.cmp(&b.0))
                })
                .map_or(player_transform.translation.truncate(), |client| client.1)
        } else {
            player_transform.translation.truncate()
        };
        let to_player = player_position - enemy_position;
        let direction = to_player.normalize_or_zero();
        let distance = to_player.length();
        let navigation_direction = next_navigation_direction(
            enemy_position,
            player_position,
            ROOM_HALF_SIZE,
            enemy.size,
            &navigation_obstacles,
        );
        let retreat_target =
            bounded_entity_position(enemy_position - direction * 220.0, enemy.size);
        let retreat_direction = next_navigation_direction(
            enemy_position,
            retreat_target,
            ROOM_HALF_SIZE,
            enemy.size,
            &navigation_obstacles,
        );
        let health_fraction = f32::from(enemy.health) / f32::from(enemy.max_health);
        let previous_cue = enemy.intent.cue;
        enemy.intent = enemy.brain.tick(
            delta,
            EnemyObservation {
                distance_to_player: distance,
                direction_to_player: direction,
                navigation_direction,
                retreat_direction,
                has_line_of_sight: has_line_of_sight(
                    enemy_position,
                    player_position,
                    &navigation_obstacles,
                ),
                repelled: state.items.equipment.effects().repel_enemies,
                health_fraction,
                attacks_allowed: player.sleep_remaining <= 0.35,
                cadence_multiplier: state.run.difficulty().cadence_multiplier,
            },
        );
        if matches!(
            state.lab.current,
            Some(CombatLabEncounter::TrainerTarget | CombatLabEncounter::AutomaticTarget)
        ) {
            enemy.intent = EnemyIntent::IDLE;
        }
        if previous_cue != EnemyCue::Telegraph
            && enemy.intent.cue == EnemyCue::Telegraph
            && enemy.brain.assignment()
        {
            volunteer::spawn_assignment(
                &mut commands,
                enemy_entity,
                player_transform.translation.truncate(),
                enemy.brain.archetype() == EnemyArchetype::VolunteerBoss && health_fraction <= 0.5,
            );
            state.audio.emit(
                AudioCue::EnemyTelegraph(EnemyAttackPattern::SingleShot),
                enemy.encounter_slot as u32,
            );
        }
        if previous_cue != EnemyCue::Telegraph
            && enemy.intent.cue == EnemyCue::Telegraph
            && let Some(preview) = enemy.intent.attack_preview
        {
            let archetype = enemy.brain.archetype();
            state.audio.emit(
                AudioCue::EnemyTelegraph(preview.pattern),
                feedback_seed(enemy_position, enemy.encounter_slot as u32),
            );
            let bark_kind = match preview.pattern {
                EnemyAttackPattern::Charge => Some(BossBarkKind::Charge),
                EnemyAttackPattern::Spread | EnemyAttackPattern::TissueSpiral => {
                    Some(BossBarkKind::Volley)
                }
                EnemyAttackPattern::Lunge
                | EnemyAttackPattern::SingleShot
                | EnemyAttackPattern::Embrace
                | EnemyAttackPattern::BoundarySweep => None,
            };
            if archetype.is_boss()
                && let Some(kind) = bark_kind
            {
                state.boss_barks.push(BossBarkRequest {
                    owner: enemy_entity,
                    archetype,
                    kind,
                });
            }
        }
        if previous_cue != EnemyCue::Attack
            && enemy.intent.cue == EnemyCue::Attack
            && let Some(preview) = enemy.intent.attack_preview
        {
            state.feedback.push(CombatFeedback {
                kind: CombatFeedbackKind::EnemyAttack {
                    pattern: preview.pattern,
                },
                position: enemy_position,
                direction: preview.direction,
                palette: feedback_palette_for_enemy(enemy.brain.archetype()),
                seed: feedback_seed(enemy_position, enemy.encounter_slot as u32),
            });
        }
        if enemy.intent.cue == EnemyCue::Chase && enemy.intent.speed > 0.0 {
            let separation =
                enemy_separation_direction(enemy.encounter_slot, enemy_position, &enemy_positions);
            enemy.intent.movement_direction =
                (enemy.intent.movement_direction + separation * 0.8).normalize_or_zero();
        }
        if let Some(shot_direction) = enemy.intent.projectile_direction {
            let projectile_visual = enemy_projectile_visual(enemy.brain.archetype());
            let spread = enemy.intent.projectile_spread_radians.unwrap_or(0.0);
            let angles: &[f32] = if spread > 0.0 {
                &[-spread, 0.0, spread]
            } else {
                &[0.0]
            };
            for angle in angles {
                let projectile_direction = rotate_direction(shot_direction, *angle);
                commands.spawn((
                    Sprite::from_color(projectile_visual.color, projectile_visual.size),
                    Transform::from_translation(
                        (enemy_position + projectile_direction * (enemy.size.x / 2.0 + 12.0))
                            .extend(0.7),
                    ),
                    EnemyProjectile {
                        velocity: projectile_direction * ENEMY_PROJECTILE_SPEED,
                        remaining_seconds: 2.0,
                    },
                ));
            }
        }
        if let Some(ring) = enemy.intent.projectile_ring {
            let projectile_visual = enemy_projectile_visual(enemy.brain.archetype());
            for projectile_direction in radial_ring_directions(ring) {
                commands.spawn((
                    Sprite::from_color(projectile_visual.color, projectile_visual.size),
                    Transform::from_translation(
                        (enemy_position + projectile_direction * (enemy.size.x / 2.0 + 12.0))
                            .extend(0.7),
                    ),
                    EnemyProjectile {
                        velocity: projectile_direction * ENEMY_PROJECTILE_SPEED,
                        remaining_seconds: 2.0,
                    },
                ));
            }
        }
        let infection_slowdown = if enemy.infected { 0.65 } else { 1.0 };
        let intentional_movement = enemy.intent.movement_direction
            * enemy.intent.speed
            * infection_slowdown
            * delta
            * gratitude.movement_factor(&state.run, enemy_position, false);
        let new_position = move_around_obstacles(
            enemy_position,
            intentional_movement + enemy.knockback * delta,
            enemy.size,
            &obstacle_values,
        );
        transform.translation = new_position.extend(transform.translation.z);
        enemy.stagger_remaining = (enemy.stagger_remaining - delta).max(0.0);
        if enemy_wall_slam(
            &enemy,
            enemy_position,
            intentional_movement,
            delta,
            &obstacle_values,
        ) {
            enemy.stagger_remaining = 0.9;
            enemy.broken_shield_source = enemy.shield_source.take();
            enemy.brain.interrupt_into_recovery(1.35);
            enemy.knockback = Vec2::ZERO;
            enemy.intent = EnemyIntent {
                cue: EnemyCue::Recover,
                recovery_progress: Some(0.0),
                ..EnemyIntent::IDLE
            };
            state.feedback.push(CombatFeedback {
                kind: CombatFeedbackKind::WallSlam,
                position: new_position,
                direction: -intentional_movement.normalize_or_zero(),
                palette: FeedbackPalette::Wall,
                seed: feedback_seed(new_position, enemy.encounter_slot as u32),
            });
        }
        enemy.knockback *= (-8.0 * delta).exp();
        enemy.hit_flash_remaining = (enemy.hit_flash_remaining - delta).max(0.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EnemyProjectileVisual {
    color: Color,
    size: Vec2,
}

fn enemy_wall_slam(
    enemy: &TestEnemy,
    origin: Vec2,
    movement: Vec2,
    delta: f32,
    obstacles: &[RoomObstacle],
) -> bool {
    if enemy.stagger_remaining > 0.0 {
        return false;
    }
    let blocked = |displacement| {
        move_around_obstacles(origin, displacement, enemy.size, obstacles)
            .distance_squared(origin + displacement)
            > 1.0
    };
    (enemy.intent.can_damage && blocked(movement))
        || (enemy.knockback.length() >= 180.0 && blocked(movement + enemy.knockback * delta))
}

fn enemy_projectile_visual(archetype: EnemyArchetype) -> EnemyProjectileVisual {
    match archetype {
        EnemyArchetype::SupplyCart
        | EnemyArchetype::VolunteerCoordinator
        | EnemyArchetype::VolunteerBoss => EnemyProjectileVisual {
            color: Color::srgb(0.90, 0.71, 0.32),
            size: ENEMY_PROJECTILE_SIZE,
        },
        EnemyArchetype::DinkTank => EnemyProjectileVisual {
            color: Color::srgb(0.95, 0.82, 0.22),
            size: Vec2::splat(12.0),
        },
        EnemyArchetype::GoonKing => EnemyProjectileVisual {
            color: Color::srgb(0.9, 0.86, 0.74),
            size: Vec2::new(14.0, 8.0),
        },
        EnemyArchetype::Lunger
        | EnemyArchetype::RangedCoward
        | EnemyArchetype::AccountabilityPartner
        | EnemyArchetype::AffirmationDispenser => EnemyProjectileVisual {
            color: Color::srgb(1.0, 0.38, 0.12),
            size: ENEMY_PROJECTILE_SIZE,
        },
    }
}

fn rotate_direction(direction: Vec2, radians: f32) -> Vec2 {
    let (sin, cos) = radians.sin_cos();
    Vec2::new(
        direction.x * cos - direction.y * sin,
        direction.x * sin + direction.y * cos,
    )
}

fn radial_ring_directions(ring: EnemyProjectileRing) -> Vec<Vec2> {
    let projectile_count = ring.projectile_count.clamp(3, 16);
    let safe_half_angle = ring.safe_half_angle.clamp(0.0, std::f32::consts::FRAC_PI_2);
    let safe_direction = rotate_direction(
        ring.safe_direction.normalize_or(Vec2::X),
        ring.rotation_radians,
    );
    (0..projectile_count)
        .filter_map(|index| {
            let angle = std::f32::consts::TAU * f32::from(index) / f32::from(projectile_count);
            let signed_angle = (angle + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI;
            (signed_angle.abs() >= safe_half_angle).then(|| rotate_direction(safe_direction, angle))
        })
        .collect()
}

fn enemy_separation_direction(
    slot: usize,
    position: Vec2,
    enemy_positions: &[(usize, Vec2)],
) -> Vec2 {
    let mut separation = Vec2::ZERO;
    for (other_slot, other_position) in enemy_positions {
        if *other_slot == slot {
            continue;
        }
        let away = position - *other_position;
        let distance = away.length();
        if distance >= 74.0 {
            continue;
        }
        let direction = if distance <= f32::EPSILON {
            if slot < *other_slot {
                -Vec2::X
            } else {
                Vec2::X
            }
        } else {
            away / distance
        };
        separation += direction * (1.0 - distance / 74.0);
    }
    separation.normalize_or_zero()
}

fn resolve_projectile_hits(
    mut commands: Commands,
    mut state: ProjectileHitState,
    mut targets: HitTargets,
    obstacles: Query<&RoomObstacle>,
) {
    let mut sources = targets
        .enemies
        .iter()
        .filter(|(_, enemy, _)| {
            enemy.health > 0 && enemy.brain.archetype() == EnemyArchetype::AffirmationDispenser
        })
        .map(|(entity, _, transform)| (entity, transform.translation.truncate()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let obstacles = obstacles
        .iter()
        .map(|obstacle| NavigationObstacle {
            center: obstacle.center,
            size: obstacle.size,
        })
        .collect::<Vec<_>>();
    for (projectile_entity, projectile_transform, mut projectile) in &mut targets.projectiles {
        for (enemy_entity, mut enemy, enemy_transform) in &mut targets.enemies {
            if enemy.health == 0
                || enemy.brain.is_revealing()
                || projectile.hit_enemies.contains(&Some(enemy_entity))
            {
                continue;
            }
            if overlaps(
                projectile_transform.translation.truncate(),
                PROJECTILE_SIZE,
                enemy_transform.translation.truncate(),
                enemy.size,
            ) {
                let Some(spent) = projectile.register_hit(enemy_entity) else {
                    continue;
                };
                if spent {
                    commands.entity(projectile_entity).despawn();
                }
                state.run.record_hit();
                let archetype = enemy.brain.archetype();
                let shielded = enemy.stagger_remaining <= 0.0
                    && enemy.shield_source.is_some_and(|source| {
                        sources.get(&source).is_some_and(|origin| {
                            origin.distance_squared(enemy_transform.translation.truncate())
                                <= support::SUPPORT_RANGE.powi(2)
                                && has_line_of_sight(
                                    *origin,
                                    enemy_transform.translation.truncate(),
                                    &obstacles,
                                )
                        })
                    });
                let palette = if shielded {
                    FeedbackPalette::Approval
                } else {
                    feedback_palette_for_enemy(archetype)
                };
                let shot_direction = (projectile_transform.rotation * Vec3::X)
                    .truncate()
                    .normalize_or_zero();
                let previous_health = enemy.health;
                if shielded {
                    enemy.broken_shield_source = enemy.shield_source.take();
                } else {
                    enemy.health = enemy
                        .health
                        .saturating_sub(if enemy.stagger_remaining > 0.0 { 2 } else { 1 });
                }
                enemy.hit_flash_remaining = 0.08;
                if archetype == EnemyArchetype::VolunteerCoordinator
                    && enemy.brain.cue() == EnemyCue::Telegraph
                {
                    enemy.brain.interrupt_into_recovery(1.3);
                    enemy.intent = EnemyIntent::IDLE;
                }
                let impact_direction = (enemy_transform.translation.truncate()
                    - projectile_transform.translation.truncate())
                .normalize_or_zero();
                enemy.knockback = (enemy.knockback
                    + impact_direction * 80.0 * projectile.knockback_multiplier)
                    .clamp_length_max(420.0);
                state.shake.kick(0.09, 4.0);
                state.feedback.push(CombatFeedback {
                    kind: CombatFeedbackKind::Impact,
                    position: enemy_transform.translation.truncate(),
                    direction: shot_direction,
                    palette,
                    seed: state.run.stats.shots_hit,
                });
                if archetype.is_boss()
                    && crossed_half_health(previous_health, enemy.health, enemy.max_health)
                {
                    enemy.hit_flash_remaining = 0.2;
                    state.boss_barks.push(BossBarkRequest {
                        owner: enemy_entity,
                        archetype,
                        kind: BossBarkKind::PhaseTwo,
                    });
                    state.feedback.push(CombatFeedback {
                        kind: CombatFeedbackKind::BossPhaseTransition,
                        position: enemy_transform.translation.truncate(),
                        direction: shot_direction,
                        palette: FeedbackPalette::Boss,
                        seed: feedback_seed(enemy_transform.translation.truncate(), 0xb055),
                    });
                }
                if enemy.health == 0 {
                    sources.remove(&enemy_entity);
                    state.feedback.push(CombatFeedback {
                        kind: CombatFeedbackKind::EnemyDeath,
                        position: enemy_transform.translation.truncate(),
                        direction: shot_direction,
                        palette,
                        seed: state.run.stats.enemies_defeated.saturating_add(1),
                    });
                    commands.entity(enemy_entity).despawn();
                    let center = targets.connection_sources.get(enemy_entity).ok();
                    let outcome = if let Some(source) = center {
                        state
                            .run
                            .defeat_connection_enemy(source.0, enemy.encounter_slot)
                    } else {
                        state.run.defeat_current_enemy(enemy.encounter_slot)
                    };
                    if outcome.newly_cleared
                        || center.is_some()
                        || state.run.map.current().volunteer.is_some()
                    {
                        state.checkpoint.active();
                    }
                    if outcome.room_cleared {
                        state.feedback.push(CombatFeedback {
                            kind: CombatFeedbackKind::RoomCleared {
                                boss: archetype.is_boss(),
                            },
                            position: enemy_transform.translation.truncate(),
                            direction: Vec2::Y,
                            palette: FeedbackPalette::RoomClear,
                            seed: state.run.stats.enemies_defeated,
                        });
                    }
                    if outcome.room_cleared {
                        for hostile_projectile in &targets.enemy_projectiles {
                            commands.entity(hostile_projectile).despawn();
                        }
                    }
                    if outcome.room_cleared
                        && center.is_none()
                        && let Some(kind) = state
                            .run
                            .map
                            .current()
                            .item_reward
                            .as_ref()
                            .map(|item| item.kind)
                    {
                        spawn_item_pickup(
                            &mut commands,
                            &state.visuals,
                            kind,
                            enemy_transform.translation.truncate(),
                        );
                        state.round.item_prompt_visible = true;
                    }
                    state.shake.kick(0.2, 9.0);
                }
                if spent {
                    break;
                }
            }
        }
    }
    for (_, mut enemy, _) in &mut targets.enemies {
        if enemy
            .shield_source
            .is_some_and(|source| !sources.contains_key(&source))
        {
            enemy.shield_source = None;
        }
    }
}

fn crossed_half_health(previous: u8, current: u8, maximum: u8) -> bool {
    previous.saturating_mul(2) > maximum && current.saturating_mul(2) <= maximum
}

fn damage_player(
    mut commands: Commands,
    mut state: PlayerDamageState,
    mut players: Query<(&mut Player, &Transform)>,
    mut sources: DamageSources,
    obstacles: Query<&RoomObstacle>,
) {
    if !state.run.combat_active() {
        return;
    }
    let Ok((mut player, player_transform)) = players.single_mut() else {
        return;
    };
    if player.invulnerability_remaining > 0.0 || player.dash_remaining > 0.0 {
        return;
    }
    for (projectile_entity, projectile_transform) in &sources.projectiles {
        if !overlaps(
            player_transform.translation.truncate(),
            PLAYER_SIZE,
            projectile_transform.translation.truncate(),
            ENEMY_PROJECTILE_SIZE,
        ) {
            continue;
        }
        commands.entity(projectile_entity).despawn();
        let away = (player_transform.translation.truncate()
            - projectile_transform.translation.truncate())
        .normalize_or_zero();
        damage_player_once(
            &mut player,
            player_transform.translation.truncate(),
            away,
            &mut state.shake,
            &mut state.feedback,
            &mut state.run,
            &mut state.checkpoint,
        );
        return;
    }
    for (mut enemy, enemy_transform) in &mut sources.enemies {
        let partner_hit = if enemy.brain.archetype() == EnemyArchetype::AccountabilityPartner {
            let obstacles = obstacles.iter().copied().collect::<Vec<_>>();
            enemy.intent.attack_preview.is_some_and(|preview| {
                partner_attack_hits(
                    enemy_transform.translation.truncate(),
                    player_transform.translation.truncate(),
                    preview,
                    &obstacles,
                )
            })
        } else {
            false
        };
        if !enemy.intent.can_damage
            || !(partner_hit
                || (enemy.brain.archetype() != EnemyArchetype::AccountabilityPartner
                    && overlaps(
                        player_transform.translation.truncate(),
                        PLAYER_SIZE,
                        enemy_transform.translation.truncate(),
                        enemy.size,
                    )))
        {
            continue;
        }
        let away = (player_transform.translation.truncate()
            - enemy_transform.translation.truncate())
        .normalize_or_zero();
        damage_player_once(
            &mut player,
            player_transform.translation.truncate(),
            away,
            &mut state.shake,
            &mut state.feedback,
            &mut state.run,
            &mut state.checkpoint,
        );
        enemy.brain.interrupt_into_recovery(0.8);
        enemy.intent = EnemyIntent {
            cue: EnemyCue::Recover,
            ..EnemyIntent::IDLE
        };
        if state.items.equipment.effects().infect_enemies_on_contact && !enemy.infected {
            enemy.infected = true;
            state.feedback.push(CombatFeedback {
                kind: CombatFeedbackKind::Infection,
                position: enemy_transform.translation.truncate(),
                direction: Vec2::Y,
                palette: FeedbackPalette::Infection,
                seed: enemy.encounter_slot as u32,
            });
        }
        break;
    }
}

fn partner_attack_hits(
    origin: Vec2,
    target: Vec2,
    preview: EnemyAttackPreview,
    obstacles: &[RoomObstacle],
) -> bool {
    let width = preview_collision_half_width(preview.pattern, Vec2::ZERO);
    let reach = predicted_attack_distance(
        origin,
        preview.direction,
        preview.maximum_distance,
        width,
        obstacles,
    );
    let offset = target - origin;
    let along = offset.dot(preview.direction);
    let across = offset.perp_dot(preview.direction).abs();
    along >= 0.0
        && along <= reach
        && across <= width + PLAYER_SIZE.x * 0.5
        && obstacles.iter().all(|obstacle| {
            ballistics::box_impact(origin, offset, obstacle.center, obstacle.size * 0.5).is_none()
        })
}

fn damage_player_once(
    player: &mut Player,
    position: Vec2,
    away: Vec2,
    shake: &mut CameraShake,
    feedback: &mut CombatFeedbackQueue,
    run: &mut RunWorld,
    checkpoint: &mut CheckpointRequest,
) {
    if player.invulnerability_remaining > 0.0 || player.dash_remaining > 0.0 {
        return;
    }
    if run.protective_charge {
        run.protective_charge = false;
        player.invulnerability_remaining = 0.75;
        checkpoint.active();
        feedback.push(CombatFeedback {
            kind: CombatFeedbackKind::ProtectionBreak,
            position,
            direction: away,
            palette: FeedbackPalette::Approval,
            seed: 0x5a1e,
        });
        return;
    }
    player.health = player.health.saturating_sub(1);
    run.record_damage();
    let defeated = player.health == 0 && run.defeat();
    if defeated {
        checkpoint.tombstone(run.root_seed);
    } else if run.connection.is_some() {
        checkpoint.active();
    }
    player.invulnerability_remaining = 0.75;
    player.knockback = away * 420.0;
    shake.kick(0.18, 8.0);
    feedback.push(CombatFeedback {
        kind: if defeated {
            CombatFeedbackKind::Defeat
        } else {
            CombatFeedbackKind::PlayerDamaged
        },
        position,
        direction: away,
        palette: FeedbackPalette::Player,
        seed: run.stats.damage_taken,
    });
}

fn cleanup_terminal_combat(
    mut commands: Commands,
    run: Res<RunWorld>,
    mut enemies: Query<&mut TestEnemy>,
    projectiles: Query<Entity, With<EnemyProjectile>>,
) {
    if !matches!(run.phase, RunPhase::Defeated | RunPhase::Extracted) {
        return;
    }
    for entity in &projectiles {
        commands.entity(entity).despawn();
    }
    for mut enemy in &mut enemies {
        enemy.intent = EnemyIntent::IDLE;
    }
}

fn spawn_combat_feedback(
    mut commands: Commands,
    mut queue: ResMut<CombatFeedbackQueue>,
    mut hit_stop: ResMut<HitStop>,
    mut celebration: ResMut<RoomClearCelebration>,
    mut audio: ResMut<AudioCueQueue>,
    accessibility: Res<AccessibilitySettings>,
    transients: Query<Entity, With<FeedbackTransient>>,
) {
    let mut budget = available_feedback_budget(transients.iter().count());
    let pending = std::mem::take(&mut queue.pending);
    for feedback in pending {
        audio.emit(audio_cue_for_feedback(feedback.kind), feedback.seed);
        let hit_stop_factor = accessibility.hit_stop_factor();
        let (count, speed, lifetime, size, radial) = match feedback.kind {
            CombatFeedbackKind::ProtectionBreak => {
                spawn_feedback_pulse(
                    &mut commands,
                    feedback.position,
                    feedback_color(FeedbackPalette::Approval),
                    48.0,
                    &mut budget,
                );
                (8, 140.0, 0.22, 5.0, true)
            }
            CombatFeedbackKind::Impact => {
                hit_stop.request(NORMAL_HIT_STOP * hit_stop_factor);
                (5, 150.0, 0.16, 7.0, false)
            }
            CombatFeedbackKind::EnemyDeath => {
                hit_stop.request(DEATH_HIT_STOP * hit_stop_factor);
                (14, 230.0, 0.34, 10.0, true)
            }
            CombatFeedbackKind::PlayerDamaged | CombatFeedbackKind::Defeat => {
                hit_stop.request(NORMAL_HIT_STOP * hit_stop_factor);
                (9, 190.0, 0.24, 8.0, true)
            }
            CombatFeedbackKind::RoomCleared { boss } => {
                celebration.remaining = if boss { 1.0 } else { 0.7 };
                spawn_feedback_pulse(
                    &mut commands,
                    feedback.position,
                    feedback_color(feedback.palette),
                    if boss { 130.0 } else { 90.0 },
                    &mut budget,
                );
                spawn_room_clear_banner(&mut commands, boss, &mut budget);
                (if boss { 24 } else { 18 }, 280.0, 0.5, 11.0, true)
            }
            CombatFeedbackKind::Infection => (9, 105.0, 0.42, 7.0, true),
            CombatFeedbackKind::Sleep => (12, 75.0, 0.58, 8.0, false),
            CombatFeedbackKind::WallImpact => (3, 100.0, 0.12, 5.0, false),
            CombatFeedbackKind::WallSlam => {
                hit_stop.request(NORMAL_HIT_STOP * hit_stop_factor);
                spawn_feedback_pulse(
                    &mut commands,
                    feedback.position,
                    feedback_color(FeedbackPalette::Wall),
                    80.0,
                    &mut budget,
                );
                (14, 190.0, 0.3, 8.0, true)
            }
            CombatFeedbackKind::EnemyAttack { pattern } => match pattern {
                EnemyAttackPattern::Lunge => (4, 125.0, 0.14, 6.0, false),
                EnemyAttackPattern::SingleShot => (6, 145.0, 0.16, 6.0, false),
                EnemyAttackPattern::Charge => (8, 175.0, 0.18, 8.0, false),
                EnemyAttackPattern::Spread => (10, 165.0, 0.2, 7.0, false),
                EnemyAttackPattern::TissueSpiral => (12, 150.0, 0.24, 7.0, true),
                EnemyAttackPattern::Embrace | EnemyAttackPattern::BoundarySweep => {
                    (8, 130.0, 0.2, 7.0, false)
                }
            },
            CombatFeedbackKind::BossPhaseTransition => {
                hit_stop.request(MAX_HIT_STOP * hit_stop_factor);
                spawn_feedback_pulse(
                    &mut commands,
                    feedback.position,
                    feedback_color(feedback.palette),
                    155.0,
                    &mut budget,
                );
                (26, 310.0, 0.58, 12.0, true)
            }
        };
        spawn_feedback_particles(
            &mut commands,
            feedback,
            count,
            speed,
            lifetime,
            size,
            radial,
            &mut budget,
        );
    }
}

fn audio_cue_for_feedback(kind: CombatFeedbackKind) -> AudioCue {
    match kind {
        CombatFeedbackKind::Impact => AudioCue::Hit,
        CombatFeedbackKind::ProtectionBreak => AudioCue::ProtectionBreak,
        CombatFeedbackKind::EnemyDeath => AudioCue::EnemyDeath,
        CombatFeedbackKind::PlayerDamaged => AudioCue::PlayerDamaged,
        CombatFeedbackKind::Defeat => AudioCue::Defeat,
        CombatFeedbackKind::RoomCleared { boss: false } => AudioCue::RoomClear,
        CombatFeedbackKind::RoomCleared { boss: true } => AudioCue::BossClear,
        CombatFeedbackKind::Infection => AudioCue::Infection,
        CombatFeedbackKind::Sleep => AudioCue::Sleep,
        CombatFeedbackKind::WallImpact | CombatFeedbackKind::WallSlam => AudioCue::WallImpact,
        CombatFeedbackKind::EnemyAttack { pattern } => AudioCue::EnemyAttack(pattern),
        CombatFeedbackKind::BossPhaseTransition => AudioCue::BossPhase,
    }
}

fn available_feedback_budget(existing: usize) -> usize {
    MAX_FEEDBACK_ENTITIES.saturating_sub(existing)
}

#[allow(clippy::too_many_arguments)]
fn spawn_feedback_particles(
    commands: &mut Commands,
    feedback: CombatFeedback,
    count: usize,
    speed: f32,
    lifetime: f32,
    size: f32,
    radial: bool,
    budget: &mut usize,
) {
    let spawn_count = count.min(*budget);
    *budget -= spawn_count;
    let base_color = feedback_color(feedback.palette);
    for index in 0..spawn_count {
        let direction = deterministic_feedback_direction(
            feedback.seed,
            index,
            count,
            feedback.direction,
            radial,
        );
        let speed_variation = 0.72 + deterministic_unit(feedback.seed ^ 0xa53c, index) * 0.55;
        let color = if index % 4 == 0 {
            Color::WHITE
        } else {
            base_color
        };
        let particle_size = size * (0.72 + deterministic_unit(feedback.seed ^ 0x61d2, index) * 0.5);
        commands.spawn((
            Sprite::from_color(color, Vec2::splat(particle_size)),
            Transform {
                translation: feedback.position.extend(6.0),
                rotation: Quat::from_rotation_z(direction.to_angle()),
                ..default()
            },
            FeedbackParticle {
                velocity: direction * speed * speed_variation,
                remaining: lifetime,
                lifetime,
                angular_velocity: if index % 2 == 0 { 7.0 } else { -7.0 },
            },
            FeedbackTransient,
        ));
    }
}

fn spawn_feedback_pulse(
    commands: &mut Commands,
    position: Vec2,
    color: Color,
    growth: f32,
    budget: &mut usize,
) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    commands.spawn((
        Sprite::from_color(color.with_alpha(0.42), Vec2::splat(18.0)),
        Transform {
            translation: position.extend(5.8),
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_4),
            ..default()
        },
        FeedbackPulse {
            remaining: 0.36,
            lifetime: 0.36,
            growth,
        },
        FeedbackTransient,
    ));
}

fn spawn_room_clear_banner(commands: &mut Commands, boss: bool, budget: &mut usize) {
    if *budget == 0 {
        return;
    }
    *budget -= 1;
    commands.spawn((
        Text2d::new(if boss { "BOSS CLEARED" } else { "ROOM CLEAR" }),
        TextColor(if boss {
            Color::srgb(1.0, 0.45, 0.25)
        } else {
            Color::srgb(1.0, 0.88, 0.35)
        }),
        Transform::from_xyz(0.0, 90.0, 10.0),
        RoomClearBanner {
            remaining: if boss { 1.0 } else { 0.7 },
        },
        FeedbackTransient,
    ));
}

#[allow(clippy::type_complexity)]
fn animate_combat_feedback(
    mut commands: Commands,
    time: Res<Time>,
    mut celebration: ResMut<RoomClearCelebration>,
    mut particles: Query<
        (Entity, &mut FeedbackParticle, &mut Transform),
        (Without<FeedbackPulse>, Without<RoomClearBanner>),
    >,
    mut pulses: Query<
        (Entity, &mut FeedbackPulse, &mut Transform),
        (Without<FeedbackParticle>, Without<RoomClearBanner>),
    >,
    mut banners: Query<
        (Entity, &mut RoomClearBanner, &mut Transform),
        (Without<FeedbackParticle>, Without<FeedbackPulse>),
    >,
) {
    let delta = time.delta_secs();
    celebration.remaining = (celebration.remaining - delta).max(0.0);
    for (entity, mut particle, mut transform) in &mut particles {
        particle.remaining -= delta;
        if particle.remaining <= 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        transform.translation += (particle.velocity * delta).extend(0.0);
        transform.rotate_z(particle.angular_velocity * delta);
        particle.velocity *= (-7.0 * delta).exp();
        let life = (particle.remaining / particle.lifetime).clamp(0.0, 1.0);
        transform.scale = Vec3::splat(0.3 + life * 0.7);
    }
    for (entity, mut pulse, mut transform) in &mut pulses {
        pulse.remaining -= delta;
        if pulse.remaining <= 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let progress = 1.0 - pulse.remaining / pulse.lifetime;
        transform.scale = Vec3::splat(1.0 + progress * pulse.growth / 18.0);
        transform.rotate_z(delta * 1.5);
    }
    for (entity, mut banner, mut transform) in &mut banners {
        banner.remaining -= delta;
        if banner.remaining <= 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let pop = (banner.remaining * 16.0).sin().abs() * 0.06;
        transform.scale = Vec3::splat(1.0 + pop);
    }
}

fn feedback_color(palette: FeedbackPalette) -> Color {
    match palette {
        FeedbackPalette::Player => Color::srgb(0.4, 0.9, 1.0),
        FeedbackPalette::Lunger => Color::srgb(0.82, 0.35, 1.0),
        FeedbackPalette::Coward => Color::srgb(0.25, 0.9, 0.82),
        FeedbackPalette::Boss => Color::srgb(1.0, 0.18, 0.42),
        FeedbackPalette::Infection => Color::srgb(0.48, 0.78, 0.2),
        FeedbackPalette::Sleep => Color::srgb(0.68, 0.4, 1.0),
        FeedbackPalette::RoomClear => Color::srgb(1.0, 0.82, 0.22),
        FeedbackPalette::Wall => Color::srgb(0.62, 0.66, 0.74),
        FeedbackPalette::Approval => Color::srgb(1.0, 0.83, 0.25),
    }
}

fn feedback_palette_for_enemy(archetype: EnemyArchetype) -> FeedbackPalette {
    match archetype {
        EnemyArchetype::SupplyCart
        | EnemyArchetype::VolunteerCoordinator
        | EnemyArchetype::VolunteerBoss => FeedbackPalette::Boss,
        EnemyArchetype::AccountabilityPartner => FeedbackPalette::Wall,
        EnemyArchetype::AffirmationDispenser => FeedbackPalette::Approval,
        EnemyArchetype::Lunger => FeedbackPalette::Lunger,
        EnemyArchetype::RangedCoward => FeedbackPalette::Coward,
        EnemyArchetype::DinkTank | EnemyArchetype::GoonKing => FeedbackPalette::Boss,
    }
}

fn deterministic_feedback_direction(
    seed: u32,
    index: usize,
    count: usize,
    base_direction: Vec2,
    radial: bool,
) -> Vec2 {
    let fraction = (index as f32 + 0.5) / count.max(1) as f32;
    let jitter = (deterministic_unit(seed, index) - 0.5) * 0.24;
    let angle = if radial {
        fraction * std::f32::consts::TAU + jitter
    } else {
        base_direction.normalize_or(Vec2::X).to_angle() + (fraction - 0.5) * 1.7 + jitter
    };
    Vec2::new(angle.cos(), angle.sin())
}

fn deterministic_unit(seed: u32, index: usize) -> f32 {
    let mut value = seed ^ (index as u32).wrapping_mul(0x9e37_79b9);
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb_352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846c_a68b);
    value ^= value >> 16;
    value as f32 / u32::MAX as f32
}

fn feedback_seed(position: Vec2, salt: u32) -> u32 {
    let x = position.x.round() as i32 as u32;
    let y = position.y.round() as i32 as u32;
    x.wrapping_mul(0x9e37_79b9) ^ y.rotate_left(16) ^ salt
}

#[allow(clippy::type_complexity)]
fn update_attack_visuals(
    mut commands: Commands,
    time: Res<Time>,
    accessibility: Res<AccessibilitySettings>,
    obstacles: Query<&RoomObstacle>,
    enemies: Query<
        (&TestEnemy, &Transform),
        (
            With<TestEnemy>,
            Without<AttackTelegraphBand>,
            Without<RecoverySegment>,
        ),
    >,
    mut bands: Query<
        (
            Entity,
            &mut AttackTelegraphBand,
            &mut Sprite,
            &mut Transform,
            &mut Visibility,
        ),
        (Without<TestEnemy>, Without<RecoverySegment>),
    >,
    mut recovery_segments: Query<
        (
            Entity,
            &RecoverySegment,
            &mut Sprite,
            &mut Transform,
            &mut Visibility,
        ),
        (Without<TestEnemy>, Without<AttackTelegraphBand>),
    >,
) {
    let delta = time.delta_secs();
    let obstacle_values = obstacles.iter().copied().collect::<Vec<_>>();
    for (entity, mut band, mut sprite, mut transform, mut visibility) in &mut bands {
        let Ok((enemy, enemy_transform)) = enemies.get(band.owner) else {
            commands.entity(entity).despawn();
            continue;
        };
        let enemy_position = enemy_transform.translation.truncate();
        let active_preview = match enemy.intent.cue {
            EnemyCue::Telegraph => {
                if let Some(preview) = enemy.intent.attack_preview {
                    band.last_preview = Some(preview);
                    band.last_origin = enemy_position;
                    band.trail_remaining = 0.0;
                }
                enemy.intent.attack_preview
            }
            EnemyCue::Attack => {
                if band.last_preview.is_none() {
                    band.last_origin = enemy_position;
                }
                if let Some(preview) = enemy.intent.attack_preview {
                    band.last_preview = Some(preview);
                }
                band.trail_remaining = 0.16;
                band.last_preview
            }
            EnemyCue::Recover if band.trail_remaining > 0.0 => {
                band.trail_remaining = (band.trail_remaining - delta).max(0.0);
                band.last_preview
            }
            EnemyCue::Chase | EnemyCue::Recover => {
                band.last_preview = None;
                None
            }
        };
        let Some(preview) = active_preview else {
            *visibility = Visibility::Hidden;
            continue;
        };
        let Some(direction) = preview_ray_direction(preview, band.ray_index) else {
            *visibility = Visibility::Hidden;
            continue;
        };
        let warning_active = enemy.intent.cue == EnemyCue::Telegraph;
        let trail_active = enemy.intent.cue != EnemyCue::Telegraph;
        if trail_active && matches!(band.layer, TelegraphLayer::Base) {
            *visibility = Visibility::Hidden;
            continue;
        }
        let collision_half_width = preview_collision_half_width(preview.pattern, enemy.size);
        let full_distance = predicted_attack_distance(
            band.last_origin,
            direction,
            preview.maximum_distance,
            collision_half_width,
            &obstacle_values,
        );
        let displayed_distance = if warning_active && matches!(band.layer, TelegraphLayer::Fill) {
            full_distance * (0.12 + preview.progress * 0.88)
        } else {
            full_distance
        };
        if displayed_distance <= 1.0 {
            *visibility = Visibility::Hidden;
            continue;
        }
        let alpha = (if warning_active {
            match band.layer {
                TelegraphLayer::Base => 0.16,
                TelegraphLayer::Fill => 0.48 + preview.progress * 0.3,
            }
        } else {
            0.68 * (band.trail_remaining / 0.16).clamp(0.0, 1.0)
        }) * accessibility.telegraph_factor();
        sprite.color = if preview.pattern == EnemyAttackPattern::TissueSpiral {
            Color::srgba(0.24, 0.95, 0.72, alpha)
        } else if warning_active {
            Color::srgba(1.0, 0.58, 0.08, alpha)
        } else {
            Color::srgba(1.0, 0.08, 0.14, alpha)
        };
        sprite.custom_size = Some(Vec2::new(
            displayed_distance,
            preview_visual_width(preview.pattern),
        ));
        transform.translation = (band.last_origin + direction * displayed_distance * 0.5)
            .extend(transform.translation.z);
        transform.rotation = Quat::from_rotation_z(direction.to_angle());
        *visibility = Visibility::Visible;
    }

    for (entity, segment, mut sprite, mut transform, mut visibility) in &mut recovery_segments {
        let Ok((enemy, enemy_transform)) = enemies.get(segment.owner) else {
            commands.entity(entity).despawn();
            continue;
        };
        let Some(progress) = enemy.intent.recovery_progress else {
            *visibility = Visibility::Hidden;
            continue;
        };
        let angle = f32::from(segment.index) * std::f32::consts::FRAC_PI_2;
        let radius = enemy.size.max_element() * (0.68 - progress * 0.18);
        let direction = Vec2::new(angle.cos(), angle.sin());
        sprite.color = Color::srgba(0.64, 0.32, 0.78, 0.62 - progress * 0.2);
        sprite.custom_size = Some(Vec2::new(enemy.size.max_element() * 0.28, 5.0));
        transform.translation =
            (enemy_transform.translation.truncate() + direction * radius).extend(0.28);
        transform.rotation = Quat::from_rotation_z(angle + std::f32::consts::FRAC_PI_2);
        *visibility = Visibility::Visible;
    }
}

fn preview_ray_direction(preview: EnemyAttackPreview, ray_index: i8) -> Option<Vec2> {
    match preview.pattern {
        EnemyAttackPattern::BoundarySweep if preview.progress >= 1.0 => {
            (ray_index == 0).then_some(preview.direction)
        }
        EnemyAttackPattern::Spread | EnemyAttackPattern::BoundarySweep => Some(rotate_direction(
            preview.direction,
            f32::from(ray_index) * preview.spread_radians,
        )),
        EnemyAttackPattern::TissueSpiral if ray_index != 0 => Some(rotate_direction(
            preview.direction,
            f32::from(ray_index) * preview.spread_radians,
        )),
        EnemyAttackPattern::TissueSpiral => None,
        _ if ray_index == 0 => Some(preview.direction),
        _ => None,
    }
}

fn preview_visual_width(pattern: EnemyAttackPattern) -> f32 {
    match pattern {
        EnemyAttackPattern::Lunge => 32.0,
        EnemyAttackPattern::SingleShot => 8.0,
        EnemyAttackPattern::Charge => 72.0,
        EnemyAttackPattern::Spread => 10.0,
        EnemyAttackPattern::TissueSpiral => 7.0,
        EnemyAttackPattern::Embrace => 100.0,
        EnemyAttackPattern::BoundarySweep => 16.0,
    }
}

fn preview_collision_half_width(pattern: EnemyAttackPattern, enemy_size: Vec2) -> f32 {
    match pattern {
        EnemyAttackPattern::Embrace => 50.0,
        EnemyAttackPattern::BoundarySweep => 8.0,
        EnemyAttackPattern::Lunge | EnemyAttackPattern::Charge => enemy_size.max_element() * 0.5,
        EnemyAttackPattern::SingleShot
        | EnemyAttackPattern::Spread
        | EnemyAttackPattern::TissueSpiral => ENEMY_PROJECTILE_SIZE.max_element() * 0.5,
    }
}

fn predicted_attack_distance(
    origin: Vec2,
    direction: Vec2,
    maximum_distance: f32,
    half_width: f32,
    obstacles: &[RoomObstacle],
) -> f32 {
    let direction = direction.normalize_or_zero();
    if direction == Vec2::ZERO {
        return 0.0;
    }
    let room_min = -ROOM_HALF_SIZE + Vec2::splat(half_width);
    let room_max = ROOM_HALF_SIZE - Vec2::splat(half_width);
    let mut distance = ray_aabb_exit(origin, direction, room_min, room_max)
        .unwrap_or(0.0)
        .min(maximum_distance);
    for obstacle in obstacles {
        let extent = obstacle.size * 0.5 + Vec2::splat(half_width);
        if let Some(entry) = ray_aabb_entry(
            origin,
            direction,
            obstacle.center - extent,
            obstacle.center + extent,
        ) && entry >= 0.0
        {
            distance = distance.min(entry);
        }
    }
    distance.max(0.0)
}

fn ray_aabb_entry(origin: Vec2, direction: Vec2, minimum: Vec2, maximum: Vec2) -> Option<f32> {
    ray_aabb_interval(origin, direction, minimum, maximum).map(|(entry, _)| entry.max(0.0))
}

fn ray_aabb_exit(origin: Vec2, direction: Vec2, minimum: Vec2, maximum: Vec2) -> Option<f32> {
    ray_aabb_interval(origin, direction, minimum, maximum).map(|(_, exit)| exit.max(0.0))
}

fn ray_aabb_interval(
    origin: Vec2,
    direction: Vec2,
    minimum: Vec2,
    maximum: Vec2,
) -> Option<(f32, f32)> {
    let mut entry = f32::NEG_INFINITY;
    let mut exit = f32::INFINITY;
    for (origin_axis, direction_axis, minimum_axis, maximum_axis) in [
        (origin.x, direction.x, minimum.x, maximum.x),
        (origin.y, direction.y, minimum.y, maximum.y),
    ] {
        if direction_axis.abs() <= f32::EPSILON {
            if origin_axis < minimum_axis || origin_axis > maximum_axis {
                return None;
            }
            continue;
        }
        let first = (minimum_axis - origin_axis) / direction_axis;
        let second = (maximum_axis - origin_axis) / direction_axis;
        entry = entry.max(first.min(second));
        exit = exit.min(first.max(second));
        if entry > exit {
            return None;
        }
    }
    (exit >= 0.0).then_some((entry, exit))
}

fn update_combat_feedback(
    accessibility: Res<AccessibilitySettings>,
    mut players: Query<(&Player, &mut Sprite), Without<TestEnemy>>,
    mut enemies: Query<(&TestEnemy, &mut Sprite), Without<Player>>,
) {
    for (player, mut sprite) in &mut players {
        sprite.color = if accessibility.flashes_enabled && player.invulnerability_remaining > 0.0 {
            if ((player.invulnerability_remaining * 18.0).floor() as u32).is_multiple_of(2) {
                Color::WHITE
            } else {
                Color::srgb(1.0, 0.28, 0.38)
            }
        } else {
            Color::srgb(0.35, 0.85, 0.95)
        };
    }
    for (enemy, mut sprite) in &mut enemies {
        sprite.color = if accessibility.flashes_enabled && enemy.hit_flash_remaining > 0.0 {
            Color::WHITE
        } else {
            enemy_color(
                enemy.brain.archetype(),
                enemy.brain.cue(),
                enemy.infected,
                enemy.health.saturating_mul(2) <= enemy.max_health,
            )
        };
    }
}

fn update_boss_visuals(
    time: Res<Time>,
    accessibility: Res<AccessibilitySettings>,
    library: Res<CharacterVisualLibrary>,
    bosses: Query<&TestEnemy>,
    mut visuals: Query<(&mut BossVisual, &mut Sprite, &mut Transform)>,
) {
    let tick = (time.elapsed_secs() * 8.0).floor() as u32;
    for (mut visual, mut sprite, mut transform) in &mut visuals {
        let Ok(boss) = bosses.get(visual.owner) else {
            continue;
        };
        let phase_two = boss.health.saturating_mul(2) <= boss.max_health;
        let pattern = boss.intent.attack_preview.map(|preview| preview.pattern);
        if let Some(current_art) = visual.goon_king_art {
            let art = goon_king_art_for(boss.intent.cue, pattern, phase_two);
            if current_art != art {
                visual.goon_king_art = Some(art);
                sprite.image = library.goon_king_texture(art);
            }
        }

        let pose = goon_king_pose(
            boss.intent.cue,
            pattern,
            boss.intent.aim_direction.unwrap_or(Vec2::X),
            phase_two,
            tick,
        );
        transform.translation = pose.offset.extend(0.1);
        transform.rotation = Quat::from_rotation_z(pose.rotation);
        transform.scale = pose.scale.extend(1.0);
        sprite.color = if accessibility.flashes_enabled && boss.hit_flash_remaining > 0.0 {
            Color::srgb(1.0, 0.42, 0.5)
        } else if boss.infected {
            Color::srgb(0.62, 0.95, 0.6)
        } else {
            Color::WHITE
        };
    }
}

fn queue_boss_entrance_barks(
    mut queue: ResMut<BossBarkQueue>,
    bosses: Query<(Entity, &TestEnemy), Added<TestEnemy>>,
) {
    for (entity, boss) in &bosses {
        let archetype = boss.brain.archetype();
        if archetype.is_boss() {
            queue.push(BossBarkRequest {
                owner: entity,
                archetype,
                kind: BossBarkKind::Entrance,
            });
        }
    }
}

fn spawn_boss_barks(
    mut commands: Commands,
    mut queue: ResMut<BossBarkQueue>,
    run: Res<RunWorld>,
    bosses: Query<&Transform, With<TestEnemy>>,
    active_barks: Query<(Entity, &BossBark)>,
) {
    for request in queue.take_all() {
        let Some(text) = boss_bark_text_with_reflection(
            request.archetype,
            request.kind,
            run.reflection.avoidance,
            run.reflection.vulnerability,
        ) else {
            continue;
        };
        let Ok(owner_transform) = bosses.get(request.owner) else {
            continue;
        };
        let mut blocked_by_cooldown = false;
        for (entity, active) in &active_barks {
            if active.owner == request.owner {
                if active.remaining > BOSS_BARK_REPLACEMENT_WINDOW
                    && request.kind != BossBarkKind::PhaseTwo
                {
                    blocked_by_cooldown = true;
                    continue;
                }
                commands.entity(entity).despawn();
            }
        }
        if blocked_by_cooldown {
            continue;
        }
        let width = (text.chars().count() as f32 * 8.5 + 26.0).clamp(170.0, 390.0);
        let accent = match request.archetype {
            EnemyArchetype::DinkTank => Color::srgb(0.72, 1.0, 0.88),
            EnemyArchetype::GoonKing => Color::srgb(1.0, 0.7, 0.86),
            EnemyArchetype::SupplyCart
            | EnemyArchetype::VolunteerCoordinator
            | EnemyArchetype::VolunteerBoss => Color::srgb(1.0, 0.85, 0.50),
            EnemyArchetype::Lunger
            | EnemyArchetype::RangedCoward
            | EnemyArchetype::AccountabilityPartner
            | EnemyArchetype::AffirmationDispenser => Color::WHITE,
        };
        let position = boss_bark_position(owner_transform.translation.truncate());
        commands
            .spawn((
                Transform::from_translation(position.extend(9.0)),
                Visibility::Visible,
                BossBark {
                    owner: request.owner,
                    remaining: BOSS_BARK_DURATION,
                },
            ))
            .with_children(|parent| {
                parent.spawn((
                    Sprite::from_color(
                        Color::srgba(0.025, 0.03, 0.05, 0.9),
                        Vec2::new(width, 32.0),
                    ),
                    Transform::from_xyz(0.0, 0.0, 0.0),
                ));
                parent.spawn((
                    Text2d::new(text),
                    TextFont {
                        font_size: FontSize::Px(16.0),
                        ..default()
                    },
                    TextColor(accent),
                    Transform::from_xyz(0.0, -1.0, 0.1),
                ));
            });
    }
}

fn update_boss_barks(
    mut commands: Commands,
    time: Res<Time>,
    bosses: Query<&Transform, With<TestEnemy>>,
    mut barks: Query<(Entity, &mut BossBark, &mut Transform), Without<TestEnemy>>,
) {
    let delta = time.delta_secs();
    for (entity, mut bark, mut transform) in &mut barks {
        bark.remaining = (bark.remaining - delta).max(0.0);
        let Ok(owner_transform) = bosses.get(bark.owner) else {
            commands.entity(entity).despawn();
            continue;
        };
        if bark.remaining <= 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        transform.translation =
            boss_bark_position(owner_transform.translation.truncate()).extend(9.0);
    }
}

fn boss_bark_position(owner_position: Vec2) -> Vec2 {
    let desired = owner_position + Vec2::new(0.0, 78.0);
    Vec2::new(
        desired.x.clamp(-370.0, 370.0),
        desired.y.clamp(-250.0, 235.0),
    )
    .round()
}

fn goon_king_art_for(
    cue: EnemyCue,
    pattern: Option<EnemyAttackPattern>,
    phase_two: bool,
) -> GoonKingArt {
    if phase_two {
        return GoonKingArt::PhaseTwo;
    }
    match (cue, pattern) {
        (EnemyCue::Recover, _) => GoonKingArt::Recover,
        (EnemyCue::Telegraph | EnemyCue::Attack, Some(EnemyAttackPattern::Charge)) => {
            GoonKingArt::Charge
        }
        (
            EnemyCue::Telegraph | EnemyCue::Attack,
            Some(EnemyAttackPattern::Spread | EnemyAttackPattern::TissueSpiral),
        ) => GoonKingArt::Volley,
        _ => GoonKingArt::Idle,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GoonKingPose {
    offset: Vec2,
    rotation: f32,
    scale: Vec2,
}

fn goon_king_pose(
    cue: EnemyCue,
    pattern: Option<EnemyAttackPattern>,
    aim_direction: Vec2,
    phase_two: bool,
    tick: u32,
) -> GoonKingPose {
    let facing = if aim_direction.x < 0.0 { -1.0 } else { 1.0 };
    let phase_jitter = if phase_two {
        if tick.is_multiple_of(2) { -1.0 } else { 1.0 }
    } else {
        0.0
    };
    let mut pose = match (cue, pattern) {
        (EnemyCue::Attack, Some(EnemyAttackPattern::Charge)) => GoonKingPose {
            offset: Vec2::new(3.0 * facing, -1.0),
            rotation: -0.07 * facing,
            scale: Vec2::new(1.08, 0.92),
        },
        (EnemyCue::Telegraph, Some(EnemyAttackPattern::Charge)) => GoonKingPose {
            offset: Vec2::new(-2.0 * facing, 0.0),
            rotation: 0.035 * facing,
            scale: Vec2::new(0.96, 1.04),
        },
        (
            EnemyCue::Telegraph | EnemyCue::Attack,
            Some(EnemyAttackPattern::Spread | EnemyAttackPattern::TissueSpiral),
        ) => GoonKingPose {
            offset: Vec2::new(0.0, 1.0),
            rotation: 0.0,
            scale: Vec2::new(0.95, 1.05),
        },
        (EnemyCue::Recover, _) => GoonKingPose {
            offset: Vec2::new(0.0, -2.0),
            rotation: -0.025 * facing,
            scale: Vec2::new(1.04, 0.96),
        },
        _ => GoonKingPose {
            offset: Vec2::new(0.0, if tick % 4 == 1 { 1.0 } else { 0.0 }),
            rotation: 0.0,
            scale: Vec2::ONE,
        },
    };
    pose.offset.x += phase_jitter;
    pose
}

fn enemy_color(archetype: EnemyArchetype, cue: EnemyCue, infected: bool, phase_two: bool) -> Color {
    match (archetype, cue, infected, phase_two) {
        (
            EnemyArchetype::AccountabilityPartner | EnemyArchetype::AffirmationDispenser,
            EnemyCue::Chase | EnemyCue::Recover,
            false,
            _,
        ) => Color::srgb(0.65, 0.74, 0.57),
        (_, EnemyCue::Telegraph, _, _) => Color::srgb(1.0, 0.65, 0.15),
        (_, EnemyCue::Attack, _, _) => Color::srgb(1.0, 0.2, 0.25),
        (_, EnemyCue::Recover, true, _) => Color::srgb(0.2, 0.5, 0.25),
        (EnemyArchetype::Lunger, EnemyCue::Recover, false, _) => Color::srgb(0.45, 0.25, 0.55),
        (EnemyArchetype::RangedCoward, EnemyCue::Recover, false, _) => {
            Color::srgb(0.16, 0.45, 0.43)
        }
        (EnemyArchetype::DinkTank, EnemyCue::Recover, false, _) => Color::srgb(0.18, 0.5, 0.5),
        (EnemyArchetype::GoonKing, EnemyCue::Recover, false, _) => Color::srgb(0.5, 0.12, 0.28),
        (_, EnemyCue::Chase, true, _) => Color::srgb(0.25, 0.75, 0.35),
        (EnemyArchetype::Lunger, EnemyCue::Chase, false, _) => Color::srgb(0.72, 0.3, 0.9),
        (EnemyArchetype::RangedCoward, EnemyCue::Chase, false, _) => Color::srgb(0.2, 0.75, 0.72),
        (EnemyArchetype::DinkTank, EnemyCue::Chase, false, false) => Color::srgb(0.2, 0.75, 0.72),
        (EnemyArchetype::DinkTank, EnemyCue::Chase, false, true) => Color::srgb(0.3, 0.9, 0.82),
        (EnemyArchetype::GoonKing, EnemyCue::Chase, false, false) => Color::srgb(0.85, 0.18, 0.48),
        (EnemyArchetype::GoonKing, EnemyCue::Chase, false, true) => Color::srgb(1.0, 0.08, 0.32),
        (
            EnemyArchetype::SupplyCart
            | EnemyArchetype::VolunteerCoordinator
            | EnemyArchetype::VolunteerBoss,
            _,
            _,
            _,
        ) => Color::srgb(0.65, 0.47, 0.20),
    }
}

fn render_ai_debug(
    ai_debug: Res<AiDebug>,
    mut gizmos: Gizmos,
    enemies: Query<(&TestEnemy, &Transform)>,
) {
    if !ai_debug.enabled {
        return;
    }
    for (enemy, transform) in &enemies {
        let start = transform.translation.truncate();
        let direction = enemy
            .intent
            .aim_direction
            .unwrap_or(enemy.intent.movement_direction);
        let color = match enemy.intent.cue {
            EnemyCue::Chase => Color::srgb(0.25, 0.9, 0.95),
            EnemyCue::Telegraph => Color::srgb(1.0, 0.75, 0.15),
            EnemyCue::Attack => Color::srgb(1.0, 0.15, 0.2),
            EnemyCue::Recover => Color::srgb(0.65, 0.4, 0.75),
        };
        gizmos.line_2d(start, start + direction * 90.0, color);
    }
}

fn update_camera_shake(
    time: Res<Time>,
    accessibility: Res<AccessibilitySettings>,
    mut shake: ResMut<CameraShake>,
    mut cameras: Query<&mut Transform, (With<Camera2d>, Without<Player>)>,
) {
    let Ok(mut transform) = cameras.single_mut() else {
        return;
    };
    if shake.remaining <= 0.0 {
        transform.translation.x = 0.0;
        transform.translation.y = 0.0;
        return;
    }
    let delta = time.delta_secs();
    shake.remaining = (shake.remaining - delta).max(0.0);
    shake.phase += delta * 90.0;
    let factor = accessibility.screen_shake_factor();
    transform.translation.x = shake.phase.sin() * shake.intensity * factor;
    transform.translation.y = (shake.phase * 1.7).cos() * shake.intensity * 0.7 * factor;
    shake.intensity *= (-12.0 * delta).exp();
}

fn update_ui_transition(
    time: Res<Time>,
    screen: Res<GameScreen>,
    run: Res<RunWorld>,
    mut transition: ResMut<UiTransition>,
    mut overlays: Query<&mut BackgroundColor, With<TransitionOverlay>>,
) {
    let changed = transition.previous_screen != *screen
        || transition.previous_phase != run.phase
        || transition.previous_floor != run.floor_number
        || transition.previous_room != run.map.current_position();
    if changed {
        transition.previous_screen = *screen;
        transition.previous_phase = run.phase;
        transition.previous_floor = run.floor_number;
        transition.previous_room = run.map.current_position();
        transition.remaining = 0.24;
    } else {
        transition.remaining = (transition.remaining - time.delta_secs()).max(0.0);
    }
    let alpha = (transition.remaining / 0.24).clamp(0.0, 1.0) * 0.72;
    for mut color in &mut overlays {
        color.0 = Color::srgba(0.01, 0.012, 0.025, alpha);
    }
}

fn transition_rooms(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mut state: RoomTransitionState,
    mut players: Query<(&mut Player, &mut Transform)>,
    entities: DynamicRoomEntities,
) {
    if state.run.phase != RunPhase::Playing || !state.run.map.current().cleared {
        return;
    }
    let Ok((mut player, mut transform)) = players.single_mut() else {
        return;
    };
    let position = transform.translation.truncate();
    let threshold = Vec2::new(
        ROOM_HALF_SIZE.x - PLAYER_SIZE.x / 2.0 - 1.0,
        ROOM_HALF_SIZE.y - PLAYER_SIZE.y / 2.0 - 1.0,
    );
    let requested = if position.y >= threshold.y && keys.pressed(KeyCode::KeyW) {
        Some(RoomDirection::North)
    } else if position.x >= threshold.x && keys.pressed(KeyCode::KeyD) {
        Some(RoomDirection::East)
    } else if position.y <= -threshold.y && keys.pressed(KeyCode::KeyS) {
        Some(RoomDirection::South)
    } else if position.x <= -threshold.x && keys.pressed(KeyCode::KeyA) {
        Some(RoomDirection::West)
    } else {
        None
    };
    let Some(direction) = requested else {
        return;
    };
    let first_visit = state.run.map.destination_is_unvisited(direction);
    if !state
        .run
        .map
        .doors(state.run.map.current_position())
        .contains(&direction)
        || !state.run.map.move_current(direction)
    {
        return;
    }

    for entity in entities
        .enemies
        .iter()
        .chain(entities.projectiles.iter())
        .chain(entities.enemy_projectiles.iter())
        .chain(entities.pickups.iter())
        .chain(entities.doors.iter())
        .chain(entities.obstacles.iter())
        .chain(entities.feedback.iter())
        .chain(entities.landmarks.iter())
    {
        commands.entity(entity).despawn();
    }
    state.round.item_prompt_visible = false;
    state.feedback.pending.clear();
    let room_event = state.items.equipment.on_room_entered(first_visit);
    apply_item_health(&mut player, &state.items.equipment);
    if state.run.map.use_current_respite() {
        player.health = player
            .health
            .saturating_add(1 + u8::from(state.run.upgrades.respite))
            .min(player.max_health);
    }
    player.knockback = Vec2::ZERO;
    player.dash_remaining = 0.0;
    player.sleep_remaining = if room_event.fell_asleep {
        SLEEP_DURATION
    } else {
        0.0
    };
    player.aim_sway_intensity = 0.0;
    transform.translation = room_entry_position(direction).extend(1.0);
    if room_event.fell_asleep {
        state.feedback.push(CombatFeedback {
            kind: CombatFeedbackKind::Sleep,
            position: transform.translation.truncate(),
            direction: -Vec2::Y,
            palette: FeedbackPalette::Sleep,
            seed: state.run.map.current_position().x as u32
                ^ (state.run.map.current_position().y as u32).rotate_left(16),
        });
    }

    spawn_doors(&mut commands, &state.run.map);
    let room = state.run.map.current();
    spawn_room_obstacles(&mut commands, room.template);
    spawn_room_landmark(&mut commands, &state.run);
    if !room.cleared {
        spawn_room_encounter(&mut commands, room, &state.character_visuals);
    } else if let Some(item) = room.item_reward.as_ref() {
        spawn_item_pickup(
            &mut commands,
            &state.visuals,
            item.kind,
            room_reward_position(room),
        );
        state.round.item_prompt_visible = true;
    }
    state.checkpoint.active();
}

fn room_entry_position(direction: RoomDirection) -> Vec2 {
    let inset = 38.0;
    match direction {
        RoomDirection::North => Vec2::new(0.0, -ROOM_HALF_SIZE.y + inset),
        RoomDirection::East => Vec2::new(-ROOM_HALF_SIZE.x + inset, 0.0),
        RoomDirection::South => Vec2::new(0.0, ROOM_HALF_SIZE.y - inset),
        RoomDirection::West => Vec2::new(ROOM_HALF_SIZE.x - inset, 0.0),
    }
}

fn update_room_visuals(
    run: Res<RunWorld>,
    celebration: Res<RoomClearCelebration>,
    mut doors: Query<&mut Sprite, (With<DoorVisual>, Without<MapTile>)>,
    mut tiles: Query<(&MapTile, &mut Sprite), Without<DoorVisual>>,
    mut icons: Query<(&MapTileIcon, &mut Text2d, &mut TextColor)>,
) {
    let doors_unlocked = run.map.current().cleared;
    for mut sprite in &mut doors {
        sprite.color = if doors_unlocked && celebration.remaining > 0.0 {
            Color::srgb(0.95, 0.9, 0.35)
        } else if doors_unlocked {
            Color::srgb(0.3, 0.7, 0.75)
        } else {
            Color::srgb(0.55, 0.12, 0.16)
        };
    }
    for (tile, mut sprite) in &mut tiles {
        let Some(room) = run.map.room(tile.position) else {
            continue;
        };
        sprite.color = if tile.position == run.map.current_position() {
            Color::srgb(1.0, 0.82, 0.25)
        } else if !room.visited {
            Color::srgb(0.12, 0.13, 0.16)
        } else if !room.cleared {
            Color::srgb(0.65, 0.18, 0.22)
        } else {
            match room.kind {
                RoomKind::Start => Color::srgb(0.25, 0.55, 0.8),
                RoomKind::Combat => Color::srgb(0.45, 0.55, 0.6),
                RoomKind::Reward => Color::srgb(0.78, 0.62, 0.2),
                RoomKind::Respite => Color::srgb(0.3, 0.72, 0.48),
                RoomKind::Boss => Color::srgb(0.8, 0.3, 0.25),
            }
        };
    }
    for (icon, mut text, mut color) in &mut icons {
        let Some(room) = run.map.room(icon.position) else {
            continue;
        };
        if icon.position == run.map.current_position() {
            **text = "@".to_owned();
            color.0 = Color::srgb(0.08, 0.08, 0.1);
        } else if !room.visited {
            **text = String::new();
        } else {
            **text = match room.kind {
                RoomKind::Reward => "R",
                RoomKind::Respite => "+",
                RoomKind::Boss => "B",
                RoomKind::Start => "S",
                RoomKind::Combat => "",
            }
            .to_owned();
            color.0 = Color::WHITE;
        }
    }
}

fn overlaps(first: Vec2, first_size: Vec2, second: Vec2, second_size: Vec2) -> bool {
    let distance = (first - second).abs();
    distance.x <= (first_size.x + second_size.x) / 2.0
        && distance.y <= (first_size.y + second_size.y) / 2.0
}

fn cursor_to_world(cursor: Vec2, window_size: Vec2) -> Vec2 {
    Vec2::new(
        cursor.x - window_size.x / 2.0,
        window_size.y / 2.0 - cursor.y,
    )
}

fn update_readout(
    data: ReadoutData,
    mut readouts: Query<(&mut Text, &mut Visibility), With<TuningReadout>>,
) {
    let Ok((mut readout, mut visibility)) = readouts.single_mut() else {
        return;
    };
    *visibility = if data.developer_hud.visible
        && *data.screen == GameScreen::Gameplay
        && data.run.phase == RunPhase::Playing
    {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };
    if *visibility == Visibility::Hidden {
        return;
    }
    let (player_health, player_max_health) = data
        .players
        .single()
        .map_or((0, PLAYER_MAX_HEALTH), |player| {
            (player.health, player.max_health)
        });
    let (enemy_health, enemy_max_health, enemies_alive) = data.enemies.iter().fold(
        (0_u16, 0_u16, 0_usize),
        |(health, max_health, count), enemy| {
            (
                health + u16::from(enemy.health),
                max_health + u16::from(enemy.max_health),
                count + 1,
            )
        },
    );
    let round_status = if data.run.phase == RunPhase::BossReflection {
        "boss defeated · choose the lie or the admission".to_owned()
    } else if data.run.phase == RunPhase::ExtractionDecision {
        "floor complete".to_owned()
    } else if data.round.item_prompt_visible {
        data.run.map.current().item_reward.as_ref().map_or_else(
            || "active".to_owned(),
            |item| {
                let verb = if data.items.equipment.equipped().is_some() {
                    "replace"
                } else {
                    "take"
                };
                format!(
                    "{} available — E {} · Q leave",
                    item.kind.definition().name,
                    verb
                )
            },
        )
    } else {
        "active".to_owned()
    };
    let mut item_status = match data.items.equipment.equipped() {
        Some(item) if data.items.inspect_open => {
            let definition = item.kind.definition();
            format!(
                "{} [{}]\n  {}\n  benefit: {}\n  drawback: {}\n  I close inspect · X drop",
                definition.name,
                if item.is_infected() {
                    "UNNAMED INFECTION"
                } else {
                    "equipped"
                },
                definition.description,
                definition.benefit,
                definition.drawback,
            )
        }
        Some(item) => {
            let condition = if item.is_infected() {
                " · UNNAMED INFECTION"
            } else {
                ""
            };
            if let Some(risk) = item.risk_percent() {
                format!(
                    "{} equipped{} · next-room risk {}% · I inspect · X drop",
                    item.kind.definition().name,
                    condition,
                    risk,
                )
            } else if let Some(vibration) = item.vibration_percent() {
                format!(
                    "{} equipped · vibration {}% · I inspect · X drop",
                    item.kind.definition().name,
                    vibration,
                )
            } else {
                format!(
                    "{} equipped · room-sleep chance {}% · I inspect · X drop",
                    item.kind.definition().name,
                    data.items.equipment.effects().sleep_chance_percent,
                )
            }
        }
        None => "cursed-passive slot empty".to_owned(),
    };
    if data.items.inspect_open
        && data.run.map.current().cleared
        && let Some(offered) = data.run.map.current().item_reward.as_ref()
    {
        let definition = offered.kind.definition();
        item_status.push_str(&format!(
            "\n  nearby {}\n  {}\n  benefit: {}\n  drawback: {}",
            definition.name, definition.description, definition.benefit, definition.drawback,
        ));
    }
    **readout = format!(
        "DEVELOPER VIEW [F10 close] · floor {} · tier {}\n\
         seed {} · score {}\n\
         WASD move · mouse aim/fire · Space dash · R reset · F3 AI debug\n\
         E take/replace · Q leave · I inspect · X drop\n\
         F2 character lab · F4 dialogue fixture · F5 bark · F6 item lab\n\
         F7 mute · F8/F9 volume\n\
         ↑/↓ move speed · ←/→ dash multiplier · PgUp/PgDn projectile speed\n\n\
         move speed: {:.0}\n\
         dash multiplier: {:.2}x\n\
         dash duration: {:.0} ms\n\
         dash cooldown: {:.2} s\n\
         projectile speed: {:.0}\n\
         player health: {}/{} · enemies: {} · combined health: {}/{}\n\
         {}\n\
         round: {} · kills: {} · damage taken: {}\n\
         hits: {} · AI debug: {} · audio: {} · save: {}",
        data.run.floor_number,
        data.run.difficulty().tier,
        data.run.root_seed,
        data.run.score,
        data.tuning.player_speed,
        data.tuning.dash_multiplier,
        data.tuning.dash_duration * 1_000.0,
        data.tuning.dash_cooldown,
        data.tuning.projectile_speed,
        player_health,
        player_max_health,
        enemies_alive,
        enemy_health,
        enemy_max_health,
        item_status,
        round_status,
        data.run.stats.enemies_defeated,
        data.run.stats.damage_taken,
        data.run.stats.shots_hit,
        if data.ai_debug.enabled { "on" } else { "off" },
        data.audio.status(),
        if data.save.error.is_some() {
            "warning"
        } else {
            "ok"
        },
    );
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn update_hud(
    screen: Res<GameScreen>,
    run: Res<RunWorld>,
    items: Res<PlayerItems>,
    round: Res<CombatRound>,
    combat_lab: Res<CombatLab>,
    players: Query<&Player>,
    enemies: Query<&TestEnemy>,
    mut readouts: Query<(
        &mut Text,
        &mut Visibility,
        Option<&HudTopReadout>,
        Option<&HudItemReadout>,
        Option<&BossHealthReadout>,
        Option<&MapLegendReadout>,
    )>,
) {
    let visible = *screen == GameScreen::Gameplay
        && (matches!(run.phase, RunPhase::Playing | RunPhase::ConnectionCenter)
            || combat_lab.is_active());
    let player = players.single().ok();
    let boss = enemies
        .iter()
        .find(|enemy| enemy.brain.archetype().is_boss());
    for (mut text, mut visibility, top, item, boss_bar, legend) in &mut readouts {
        if top.is_some() {
            *visibility = if visible {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
            if let Some(player) = player {
                **text = if let Some(encounter) = combat_lab.current {
                    format!(
                        "COMBAT LAB [NON-CANONICAL] · {}\nJEREMY  {}  {}/{}    T ITEM · F12 NEXT · ESC EXIT",
                        encounter.name(),
                        health_bar(
                            player.health,
                            player.max_health,
                            usize::from(player.max_health)
                        ),
                        player.health,
                        player.max_health,
                    )
                } else if run.connection.is_some() {
                    format!(
                        "CONNECTION CENTER\nJEREMY {}/{} - WASD move - F interact - Escape pause",
                        player.health, player.max_health
                    )
                } else {
                    format!(
                        "JEREMY  {}  {}/{}    FLOOR {}  TIER {}    SCORE {}\nSEED {} · VALIDATION {}/{} · RUN CREDITS {}",
                        health_bar(
                            player.health,
                            player.max_health,
                            usize::from(player.max_health)
                        ),
                        player.health,
                        player.max_health,
                        run.floor_number,
                        run.difficulty().tier,
                        run.score,
                        run.root_seed,
                        run.tokens,
                        run.upgrades.token_capacity(),
                        run.earned_credits,
                    )
                };
                if run.protective_charge {
                    text.0.push_str("\n[+] PROTECTION: 1 HIT");
                }
            }
        } else if item.is_some() {
            *visibility = if visible && !combat_lab.is_active() && run.connection.is_none() {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
            **text = hud_item_text(&items, &run, &round);
        } else if boss_bar.is_some() {
            let show_boss = visible && boss.is_some();
            *visibility = if show_boss {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
            if let Some(boss) = boss {
                **text = format!(
                    "{}  {}  {}/{}",
                    boss_name(boss.brain.archetype()),
                    health_bar(boss.health, boss.max_health, 20),
                    boss.health,
                    boss.max_health,
                );
            }
        } else if legend.is_some() {
            *visibility = if visible && !combat_lab.is_active() && run.connection.is_none() {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
        }
    }
}

fn health_bar(current: u8, maximum: u8, width: usize) -> String {
    let filled = if maximum == 0 {
        0
    } else {
        (usize::from(current) * width).div_ceil(usize::from(maximum))
    }
    .min(width);
    format!("{}{}", "■".repeat(filled), "□".repeat(width - filled))
}

const fn boss_name(archetype: EnemyArchetype) -> &'static str {
    match archetype {
        EnemyArchetype::DinkTank => "THE DINK TANK",
        EnemyArchetype::GoonKing => "THE GOON KING",
        EnemyArchetype::SupplyCart => "SUPPLY CART [WORKING ROLE]",
        EnemyArchetype::VolunteerCoordinator => "COORDINATOR [WORKING ROLE]",
        EnemyArchetype::VolunteerBoss => "COORDINATION BOSS [IDENTITY TBD]",
        EnemyArchetype::Lunger | EnemyArchetype::RangedCoward => "BOSS",
        EnemyArchetype::AccountabilityPartner => "ACCOUNTABILITY PARTNER",
        EnemyArchetype::AffirmationDispenser => "AFFIRMATION DISPENSER",
    }
}

fn hud_item_text(items: &PlayerItems, run: &RunWorld, round: &CombatRound) -> String {
    let mut lines = Vec::new();
    if round.item_prompt_visible
        && let Some(offered) = run.map.current().item_reward.as_ref()
    {
        lines.push(format!(
            "REWARD: {}  [E] take  [Q] leave",
            offered.kind.definition().name
        ));
    }
    match items.equipment.equipped() {
        Some(item) => {
            let condition = if item.is_infected() {
                " · INFECTED".to_owned()
            } else if let Some(vibration) = item.vibration_percent() {
                format!(" · VIBRATION {vibration}%")
            } else {
                String::new()
            };
            lines.push(format!(
                "CURSED: {}{}  [I] inspect  [X] drop",
                item.kind.definition().name,
                condition,
            ));
            if items.inspect_open {
                let definition = item.kind.definition();
                lines.push(format!(
                    "{}\n+ {}\n- {}",
                    definition.description, definition.benefit, definition.drawback
                ));
            }
        }
        None => lines.push("CURSED SLOT: empty".to_owned()),
    }
    lines.push("[Esc] pause  [F10] developer view".to_owned());
    lines.join("\n")
}

fn update_completion_readout(
    data: MenuReadoutData,
    mut readouts: Query<(&mut Text, &mut Visibility), With<CompletionReadout>>,
) {
    let Ok((mut readout, mut visibility)) = readouts.single_mut() else {
        return;
    };
    let rendered = match *data.screen {
        GameScreen::Cutscene => String::new(),
        GameScreen::Title if data.menu.catalog_open => {
            let options = progression::CATALOG
                .iter()
                .enumerate()
                .map(|(index, (label, cost))| {
                    format!(
                        "{}  {}  [{}]",
                        index + 1,
                        label,
                        if data.save.profile.owns(index) {
                            "OWNED".to_owned()
                        } else {
                            format!("{cost} credits")
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "PERSONAL GROWTH™ CATALOG\n{} credits secured\n\n{options}\n\nStarting item: {}\n1–7 purchase · Tab choose starter · Escape close\nChanges apply to NEW runs.\n{}",
                data.save.profile.credits,
                data.save
                    .profile
                    .starter
                    .map_or("NONE", |kind| kind.definition().name),
                data.save
                    .error
                    .as_deref()
                    .unwrap_or("EVERYTHING YOU NEED IS ALREADY WITHIN. TERMS APPLY.")
            )
        }
        GameScreen::Title => {
            let choices = [
                ("CONTINUE", data.save.has_continue),
                ("NEW RUN", true),
                ("RETRY LAST SEED", data.save.last_seed.is_some()),
                ("SETTINGS", true),
                ("QUIT", true),
            ];
            let options = choices
                .iter()
                .enumerate()
                .map(|(index, (label, enabled))| {
                    let marker = if index == data.menu.title_selection {
                        ">"
                    } else {
                        " "
                    };
                    let suffix = if *enabled { "" } else { " (unavailable)" };
                    format!("{marker} {label}{suffix}")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let error = data
                .save
                .error
                .as_ref()
                .map_or(String::new(), |error| format!("\n\nsave warning: {error}"));
            format!(
                "ASSISTANT MAXXING\nJEREMY HAS A LOT OF HOBBIES.\nJEREMY DOES NOT HAVE PLANS TONIGHT.\n\n{options}\n\nUp/Down · Enter\nF6 permanent-upgrade catalog\nF7 mute · F8/F9 volume ({})\nF10 environment lab\nF11 cutscene lab (next: {})\nF12 combat lab{error}",
                data.audio.status(),
                CutsceneId::preview_at(data.menu.cutscene_preview_index).preview_name(),
            )
        }
        GameScreen::Paused => {
            let labels = ["RESUME", "SETTINGS", "RETURN TO TITLE"];
            let options = labels
                .iter()
                .enumerate()
                .map(|(index, label)| menu_line(index, data.menu.pause_selection, label))
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "PAUSED\n\n{options}\n\nUp/Down · Enter · Escape resumes\nReturning to title restores the latest safe checkpoint."
            )
        }
        GameScreen::Settings => render_settings_menu(
            &data.menu,
            &data.audio,
            &data.accessibility,
            &data.preferences,
            &data.companion,
        ),
        GameScreen::Gameplay if data.combat_lab.is_active() => String::new(),
        GameScreen::Gameplay => match data.run.phase {
            RunPhase::Playing | RunPhase::ConnectionCenter => String::new(),
            RunPhase::BossReflection => {
                let boss_kind = data
                    .run
                    .map
                    .current()
                    .encounter
                    .first()
                    .map_or(EncounterEnemyKind::DinkTank, |enemy| enemy.kind);
                let script = reflection_script(boss_kind);
                let avoidance = reflection_option(
                    data.menu.reflection_selection == 0,
                    "THE LIE",
                    "AVOIDANCE",
                    script.avoidance_choice,
                );
                let vulnerability = reflection_option(
                    data.menu.reflection_selection == 1,
                    "THE ADMISSION",
                    "VULNERABILITY",
                    script.vulnerability_choice,
                );
                let companion = render_companion_reflection(&data.companion);
                format!(
                    "{}\n\n\"{}\"\n\nSELECT COPING MECHANISM.\n{}\n\n{}\n\nTHIS WILL BE USED AGAINST HIM AT EXTRACTION.\n\nPERSONAL GROWTH™\nAVOIDANCE     {}  {}/{}\nVULNERABILITY {}  {}/{}{}\n\nUp/Down · Enter",
                    script.speaker,
                    script.doctrine,
                    avoidance,
                    vulnerability,
                    health_bar(
                        data.run.reflection.avoidance,
                        MAX_REFLECTION_METER,
                        usize::from(MAX_REFLECTION_METER),
                    ),
                    data.run.reflection.avoidance,
                    MAX_REFLECTION_METER,
                    health_bar(
                        data.run.reflection.vulnerability,
                        MAX_REFLECTION_METER,
                        usize::from(MAX_REFLECTION_METER),
                    ),
                    data.run.reflection.vulnerability,
                    MAX_REFLECTION_METER,
                    companion,
                )
            }
            RunPhase::ExtractionDecision => {
                let extract = if data.menu.extraction_selection == 0 {
                    "> REACH OUT  [EXTRACT]"
                } else {
                    "  REACH OUT  [EXTRACT]"
                };
                let descend = if data.menu.extraction_selection == 1 {
                    "> FIND ANOTHER HOBBY  [DESCEND]"
                } else {
                    "  FIND ANOTHER HOBBY  [DESCEND]"
                };
                let companion = match data.companion.display() {
                    CompanionDisplay::Applied(advice) => format!(
                        "\n\nYOUR ASSISTANT CHOSE {}\n\"{}\"",
                        companion_choice_label(advice.choice),
                        advice.reason,
                    ),
                    _ => String::new(),
                };
                format!(
                    "FLOOR {} CLEARED\n\nscore: {}\nhealth carried forward · descending heals 2{}\n\n{}\n{}\n\nUp/Down · Enter",
                    data.run.floor_number, data.run.score, companion, extract, descend,
                )
            }
            RunPhase::Extracted | RunPhase::Defeated => {
                let labels = ["RETRY SEED", "NEW RUN", "TITLE"];
                let options = labels
                    .iter()
                    .enumerate()
                    .map(|(index, label)| {
                        if index == data.menu.terminal_selection {
                            format!("> {label}")
                        } else {
                            format!("  {label}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if data.run.phase == RunPhase::Extracted {
                    let epilogue = extraction_epilogue(
                        data.run.reflection.avoidance,
                        data.run.reflection.vulnerability,
                    );
                    format!(
                        "JEREMY TEXTED SOMEONE BACK\n{}\n\nOUTGOING MESSAGE\n\"{}\"\n\n{}\n\nPERSONAL GROWTH™\nAVOIDANCE     {}  {}/{}\nVULNERABILITY {}  {}/{}\n\nfloor reached: {} · floors cleared: {} · rooms: {}\nkills: {} · damage: {} · time: {:.1}s · score: {}\nseed: {}\n\n{}\n\nUp/Down · Enter",
                        epilogue.title,
                        epilogue.message,
                        epilogue.epilogue,
                        health_bar(
                            data.run.reflection.avoidance,
                            MAX_REFLECTION_METER,
                            usize::from(MAX_REFLECTION_METER),
                        ),
                        data.run.reflection.avoidance,
                        MAX_REFLECTION_METER,
                        health_bar(
                            data.run.reflection.vulnerability,
                            MAX_REFLECTION_METER,
                            usize::from(MAX_REFLECTION_METER),
                        ),
                        data.run.reflection.vulnerability,
                        MAX_REFLECTION_METER,
                        data.run.floor_number,
                        data.run.stats.floors_cleared,
                        data.run.stats.rooms_cleared,
                        data.run.stats.enemies_defeated,
                        data.run.stats.damage_taken,
                        data.run.stats.elapsed_millis as f32 / 1_000.0,
                        data.run.score,
                        data.run.root_seed,
                        options,
                    )
                } else {
                    format!(
                        "RUN ENDED\n\nseed: {}\nfloor reached: {}\nfloors cleared: {}\nrooms cleared: {}\nkills: {}\ndamage taken: {}\ntime: {:.1}s\nscore: {}\navoidance: {}\nvulnerability: {}\n\n{}\n\nUp/Down · Enter",
                        data.run.root_seed,
                        data.run.floor_number,
                        data.run.stats.floors_cleared,
                        data.run.stats.rooms_cleared,
                        data.run.stats.enemies_defeated,
                        data.run.stats.damage_taken,
                        data.run.stats.elapsed_millis as f32 / 1_000.0,
                        data.run.score,
                        data.run.reflection.avoidance,
                        data.run.reflection.vulnerability,
                        options,
                    )
                }
            }
        },
    };
    *visibility = if rendered.is_empty() {
        Visibility::Hidden
    } else {
        Visibility::Visible
    };
    **readout = rendered;
}

fn reflection_option(selected: bool, title: &str, meter: &str, choice: &str) -> String {
    let marker = if selected { ">" } else { " " };
    format!("{marker} {title}  [+1 {meter}]\n    \"{choice}\"")
}

fn menu_line(index: usize, selected: usize, label: &str) -> String {
    if index == selected {
        format!("> {label}")
    } else {
        format!("  {label}")
    }
}

fn render_companion_reflection(companion: &CompanionRuntime) -> String {
    if !companion.enabled {
        return String::new();
    }
    match companion.display() {
        CompanionDisplay::Idle => {
            "\n\nG ask your assistant · C outsource PERSONAL GROWTH™".to_owned()
        }
        CompanionDisplay::Waiting(CompanionIntent::Advise) => {
            "\n\nYOUR ASSISTANT IS THINKING...\nManual choices remain available.".to_owned()
        }
        CompanionDisplay::Waiting(CompanionIntent::Delegate) => {
            "\n\nYOU OUTSOURCED THIS DECISION...\nManual choices remain available.".to_owned()
        }
        CompanionDisplay::Advice(advice) => format!(
            "\n\nASSISTANT RECOMMENDS {}\n\"{}\"\nC accept · Enter choose manually",
            companion_choice_label(advice.choice),
            advice.reason,
        ),
        CompanionDisplay::Applied(_) => String::new(),
        CompanionDisplay::Failed(message) => {
            format!("\n\n{message}\nG or C retry · manual choices remain available")
        }
    }
}

const fn companion_choice_label(choice: CompanionChoice) -> &'static str {
    match choice {
        CompanionChoice::HideBehindHobby => "THE LIE",
        CompanionChoice::AdmitNeed => "THE ADMISSION",
    }
}

fn render_settings_menu(
    menu: &RunMenu,
    audio: &AudioSettings,
    accessibility: &AccessibilitySettings,
    runtime: &PreferenceRuntime,
    companion: &CompanionRuntime,
) -> String {
    let values = [
        format!(
            "MASTER VOLUME       {}%",
            volume_percent(audio.master_volume)
        ),
        format!(
            "EFFECTS VOLUME      {}%",
            volume_percent(audio.effects_volume)
        ),
        format!(
            "MUSIC VOLUME        {}%",
            volume_percent(audio.music_volume)
        ),
        format!("MUTE                {}", on_off(audio.muted)),
        format!(
            "SCREEN SHAKE        {}%",
            accessibility.screen_shake_percent
        ),
        format!("HIT STOP            {}%", accessibility.hit_stop_percent),
        format!(
            "DAMAGE FLASHES      {}",
            on_off(accessibility.flashes_enabled)
        ),
        format!("TELEGRAPH INTENSITY {}%", accessibility.telegraph_percent),
        format!(
            "LLM COMPANION       {}{}",
            on_off(companion.enabled),
            if companion.configured() {
                ""
            } else {
                " (UNAVAILABLE)"
            },
        ),
        "BACK".to_owned(),
    ];
    let options = values
        .iter()
        .enumerate()
        .map(|(index, label)| menu_line(index, menu.settings_selection, label))
        .collect::<Vec<_>>()
        .join("\n");
    let warning = runtime.error.as_ref().map_or(String::new(), |error| {
        format!("\n\nsettings warning: {error}")
    });
    format!("SETTINGS\n\n{options}\n\nUp/Down select · Left/Right adjust · Enter · Escape{warning}")
}

const fn on_off(value: bool) -> &'static str {
    if value { "ON" } else { "OFF" }
}

fn update_sleep_readout(
    players: Query<&Player>,
    mut readouts: Query<&mut Text, With<SleepReadout>>,
) {
    let (Ok(player), Ok(mut readout)) = (players.single(), readouts.single_mut()) else {
        return;
    };
    **readout = if player.sleep_remaining > 0.0 {
        format!("ZZZ\n{:.1}s", player.sleep_remaining)
    } else {
        String::new()
    };
}

fn render_cutscene(
    screen: Res<GameScreen>,
    cutscenes: Res<CutsceneDirector>,
    accessibility: Res<AccessibilitySettings>,
    mut visuals: CutsceneVisuals,
) {
    let Ok((mut backdrop, mut backdrop_visibility)) = visuals.backdrops.single_mut() else {
        return;
    };
    let Ok((mut readout, mut readout_visibility)) = visuals.readouts.single_mut() else {
        return;
    };
    let Ok((mut prop_transform, mut prop_visibility, mut prop_color)) = visuals.props.single_mut()
    else {
        return;
    };
    let Ok(mut handle_color) = visuals.handles.single_mut() else {
        return;
    };
    let Ok(mut prop_label) = visuals.labels.single_mut() else {
        return;
    };
    let Some(presentation) = cutscenes.presentation() else {
        *backdrop_visibility = Visibility::Hidden;
        *readout_visibility = Visibility::Hidden;
        *prop_visibility = Visibility::Hidden;
        return;
    };
    if *screen != GameScreen::Cutscene {
        *backdrop_visibility = Visibility::Hidden;
        *readout_visibility = Visibility::Hidden;
        *prop_visibility = Visibility::Hidden;
        return;
    }

    *backdrop_visibility = Visibility::Visible;
    *readout_visibility = Visibility::Visible;
    let advance_prompt = if presentation.auto_advance {
        "hurry up"
    } else {
        "continue"
    };
    let preview_banner = if presentation.preview {
        "[ NON-CANONICAL CUTSCENE LAB ]\n\n"
    } else {
        ""
    };
    **readout = format!(
        "{preview_banner}{}\n\n{}\n\nEnter/Space: {advance_prompt} · Esc: skip",
        presentation.heading, presentation.text
    );
    let backdrop_color = if accessibility.flashes_enabled {
        presentation
            .backdrop
            .flash_color
            .unwrap_or(presentation.backdrop.color)
    } else {
        presentation.backdrop.color
    };
    *backdrop = BackgroundColor(Color::srgb(
        backdrop_color[0],
        backdrop_color[1],
        backdrop_color[2],
    ));

    let (style, progress) = match presentation.prop {
        CutscenePropCue::Hidden => {
            *prop_visibility = Visibility::Hidden;
            return;
        }
        CutscenePropCue::Animate(style) => (style, presentation.beat_progress.powi(2)),
        CutscenePropCue::Hold(style) => (style, 1.0),
    };
    *prop_visibility = Visibility::Visible;
    **prop_label = style.label.to_owned();
    *prop_color = BackgroundColor(Color::srgb(
        style.face_color[0],
        style.face_color[1],
        style.face_color[2],
    ));
    *handle_color = BackgroundColor(Color::srgb(
        style.handle_color[0],
        style.handle_color[1],
        style.handle_color[2],
    ));
    prop_transform.translation = Val2::px(
        style.start_translation[0]
            + (style.end_translation[0] - style.start_translation[0]) * progress,
        style.start_translation[1]
            + (style.end_translation[1] - style.start_translation[1]) * progress,
    );
    prop_transform.rotation = Rot2::radians(
        style.start_rotation + (style.end_rotation - style.start_rotation) * progress,
    );
}

fn update_dialogue_readout(
    dialogue: Res<GameDialogue>,
    mut readouts: Query<(&mut Text, &mut Visibility), With<DialogueReadout>>,
) {
    let Ok((mut readout, mut visibility)) = readouts.single_mut() else {
        return;
    };
    let Some(view) = dialogue.director.active_view() else {
        **readout = String::new();
        *visibility = Visibility::Hidden;
        return;
    };

    let mut rendered = format!("[{}]\n{}", view.speaker.as_str(), view.text);
    match view.mode {
        DialogueMode::Bark => {}
        DialogueMode::Conversation if view.choices.is_empty() => {
            rendered.push_str("\n\n[Enter] continue · [Esc] close");
        }
        DialogueMode::Conversation => {
            rendered.push('\n');
            for (index, choice) in view.choices.iter().enumerate() {
                let marker = if index == view.selected_choice {
                    ">"
                } else {
                    " "
                };
                rendered.push_str(&format!("\n{marker} {}", choice.label));
            }
            rendered.push_str("\n\n[↑/↓] choose · [Enter] confirm · [Esc] close");
        }
    }
    **readout = rendered;
    *visibility = Visibility::Visible;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_values_remain_playable_and_bounded() {
        let mut tuning = FeelTuning::default();
        tuning.adjust_speed(-10_000.0);
        tuning.adjust_dash(100.0);
        tuning.adjust_projectile_speed(-10_000.0);

        assert_eq!(tuning.player_speed, 100.0);
        assert_eq!(tuning.dash_multiplier, 8.0);
        assert_eq!(tuning.projectile_speed, 200.0);
    }

    #[test]
    fn floor_recovery_restores_exactly_two_health_with_a_cap() {
        assert_eq!(floor_recovery_health(1, 5), 3);
        assert_eq!(floor_recovery_health(4, 5), 5);
        assert_eq!(floor_recovery_health(5, 5), 5);
        assert_eq!(floor_recovery_health(3, 4), 4);
    }

    #[test]
    fn menu_selection_wraps_in_both_directions() {
        assert_eq!(wrap_selection(0, -1, 4), 3);
        assert_eq!(wrap_selection(3, 1, 4), 0);
        assert_eq!(title_choice(2), TitleChoice::RetrySeed);
        assert_eq!(title_choice(3), TitleChoice::Settings);
    }

    #[test]
    fn every_extraction_ending_selects_its_matching_cutscene() {
        assert_eq!(
            extraction_cutscene_id(ExtractionEnding::Admission),
            CutsceneId::ExtractionAdmission
        );
        assert_eq!(
            extraction_cutscene_id(ExtractionEnding::HobbyShapedInvitation),
            CutsceneId::ExtractionHobbyInvitation
        );
        assert_eq!(
            extraction_cutscene_id(ExtractionEnding::UnfinishedDraft),
            CutsceneId::ExtractionUnfinishedDraft
        );
    }

    #[test]
    fn combat_lab_catalog_is_bounded_deterministic_and_matches_room_roles() {
        for (index, expected) in CombatLabEncounter::ALL.into_iter().enumerate() {
            assert_eq!(CombatLabEncounter::at(index), expected);
            let room = expected.room();
            if matches!(expected, CombatLabEncounter::Volunteer(_)) {
                assert!(room.volunteer.is_some());
                assert!(room.encounter.len() <= 2);
                continue;
            }
            assert!(room.visited);
            assert!(room.item_reward.is_none());
            if room.pod.is_some() || expected.environment_template().is_some() {
                assert!(room.cleared);
                assert!(room.encounter.is_empty());
                continue;
            }
            assert!(!room.cleared);
            assert!((1..=3).contains(&room.encounter.len()));
            assert_eq!(
                room.kind == RoomKind::Boss,
                expected.name().starts_with("THE ")
            );
            assert_eq!(
                room.encounter
                    .iter()
                    .filter(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward)
                    .count(),
                usize::from(expected == CombatLabEncounter::RangedPressure)
            );
        }
        assert_eq!(
            CombatLabEncounter::at(CombatLabEncounter::ALL.len()),
            CombatLabEncounter::LungerPack
        );
    }

    #[test]
    fn reflection_options_name_the_choice_and_its_consequence() {
        assert_eq!(
            reflection_option(true, "THE LIE", "AVOIDANCE", "IT IS JUST A HOBBY."),
            "> THE LIE  [+1 AVOIDANCE]\n    \"IT IS JUST A HOBBY.\""
        );
        assert_eq!(
            reflection_option(false, "THE ADMISSION", "VULNERABILITY", "I AM LONELY."),
            "  THE ADMISSION  [+1 VULNERABILITY]\n    \"I AM LONELY.\""
        );
    }

    #[test]
    fn settings_adjustments_are_discrete_and_bounded() {
        let mut volume = 0.95;
        adjust_volume(&mut volume, 1);
        assert_eq!(volume, 1.0);
        adjust_volume(&mut volume, -1);
        assert!((volume - 0.9).abs() < f32::EPSILON);

        let mut intensity = 100;
        cycle_percentage(&mut intensity, 1, &[0, 50, 100]);
        assert_eq!(intensity, 0);
        cycle_percentage(&mut intensity, -1, &[0, 50, 100]);
        assert_eq!(intensity, 100);
    }

    #[test]
    fn health_bars_are_capped_and_handle_zero_maximum() {
        assert_eq!(health_bar(3, 5, 5), "■■■□□");
        assert_eq!(health_bar(20, 5, 5), "■■■■■");
        assert_eq!(health_bar(0, 0, 5), "□□□□□");
    }

    #[test]
    fn terminal_checkpoint_request_supersedes_pending_active_save() {
        let mut request = CheckpointRequest::default();
        request.active();
        request.tombstone(42);
        request.active();

        assert!(!request.active);
        assert_eq!(request.tombstone_seed, Some(42));
    }

    #[test]
    fn collisions_include_touching_edges() {
        assert!(overlaps(
            Vec2::ZERO,
            Vec2::splat(10.0),
            Vec2::new(10.0, 0.0),
            Vec2::splat(10.0),
        ));
        assert!(!overlaps(
            Vec2::ZERO,
            Vec2::splat(10.0),
            Vec2::new(10.1, 0.0),
            Vec2::splat(10.0),
        ));
    }

    #[test]
    fn projectile_border_impacts_are_detected_and_clamped_to_the_visible_wall() {
        assert_eq!(room_boundary_impact_position(Vec2::ZERO), None);
        assert_eq!(
            room_boundary_impact_position(Vec2::new(ROOM_HALF_SIZE.x + 12.0, 40.0)),
            Some(Vec2::new(ROOM_HALF_SIZE.x, 40.0))
        );
        assert_eq!(
            room_boundary_impact_position(Vec2::new(
                -ROOM_HALF_SIZE.x - 8.0,
                ROOM_HALF_SIZE.y + 9.0,
            )),
            Some(Vec2::new(-ROOM_HALF_SIZE.x, ROOM_HALF_SIZE.y))
        );
    }

    #[test]
    fn cursor_coordinates_are_centered_and_y_up() {
        assert_eq!(
            cursor_to_world(Vec2::new(640.0, 360.0), Vec2::new(1280.0, 720.0)),
            Vec2::ZERO,
        );
        assert_eq!(
            cursor_to_world(Vec2::ZERO, Vec2::new(1280.0, 720.0)),
            Vec2::new(-640.0, 360.0),
        );
    }

    #[test]
    fn obstacle_collision_blocks_one_axis_and_preserves_sliding() {
        let obstacle = RoomObstacle {
            center: Vec2::ZERO,
            size: Vec2::splat(100.0),
        };
        let position = move_around_obstacles(
            Vec2::new(-80.0, 0.0),
            Vec2::new(30.0, 20.0),
            PLAYER_SIZE,
            &[obstacle],
        );

        assert_eq!(position.x, -80.0);
        assert_eq!(position.y, 20.0);
    }

    #[test]
    fn predicted_attack_paths_stop_at_obstacles_and_room_bounds() {
        let obstacle = RoomObstacle {
            center: Vec2::new(100.0, 0.0),
            size: Vec2::new(40.0, 80.0),
        };
        let blocked = predicted_attack_distance(Vec2::ZERO, Vec2::X, 1_000.0, 5.0, &[obstacle]);
        let room_limited = predicted_attack_distance(Vec2::ZERO, Vec2::X, 1_000.0, 5.0, &[]);

        assert!((blocked - 75.0).abs() < 0.001);
        assert!((room_limited - (ROOM_HALF_SIZE.x - 5.0)).abs() < 0.001);
    }

    #[test]
    fn spread_preview_generates_three_committed_rays() {
        let preview = EnemyAttackPreview {
            pattern: EnemyAttackPattern::Spread,
            direction: Vec2::X,
            progress: 0.5,
            maximum_distance: 500.0,
            spread_radians: 0.24,
        };

        let lower = preview_ray_direction(preview, -1).expect("lower ray");
        let center = preview_ray_direction(preview, 0).expect("center ray");
        let upper = preview_ray_direction(preview, 1).expect("upper ray");
        assert_eq!(center, Vec2::X);
        assert!((lower.to_angle() + 0.24).abs() < 0.0001);
        assert!((upper.to_angle() - 0.24).abs() < 0.0001);
    }

    #[test]
    fn tissue_spiral_preview_marks_the_two_safe_wedge_boundaries() {
        let preview = EnemyAttackPreview {
            pattern: EnemyAttackPattern::TissueSpiral,
            direction: Vec2::X,
            progress: 0.5,
            maximum_distance: 500.0,
            spread_radians: 0.6,
        };

        assert!(preview_ray_direction(preview, 0).is_none());
        let lower = preview_ray_direction(preview, -1).expect("lower safe boundary");
        let upper = preview_ray_direction(preview, 1).expect("upper safe boundary");
        assert!((lower.to_angle() + 0.6).abs() < 0.0001);
        assert!((upper.to_angle() - 0.6).abs() < 0.0001);
    }

    #[test]
    fn tissue_ring_is_bounded_and_leaves_the_announced_gap_empty() {
        let ring = EnemyProjectileRing {
            safe_direction: Vec2::X,
            rotation_radians: 0.42,
            projectile_count: 12,
            safe_half_angle: 0.6,
        };
        let safe_direction = rotate_direction(Vec2::X, ring.rotation_radians);
        let directions = radial_ring_directions(ring);

        assert_eq!(directions.len(), 9);
        assert!(directions.len() <= 16);
        for direction in directions {
            let angle_from_safe = direction.dot(safe_direction).clamp(-1.0, 1.0).acos();
            assert!(angle_from_safe >= ring.safe_half_angle - 0.0001);
            assert!((direction.length() - 1.0).abs() < 0.0001);
        }
    }

    #[test]
    fn boss_phase_transition_only_occurs_at_the_half_health_crossing() {
        assert!(!crossed_half_health(36, 35, 36));
        assert!(crossed_half_health(19, 18, 36));
        assert!(!crossed_half_health(18, 17, 36));
        assert!(!crossed_half_health(1, 0, 36));
    }

    #[test]
    fn goon_king_art_tracks_authoritative_attack_and_health_state() {
        assert_eq!(
            goon_king_art_for(EnemyCue::Chase, None, false),
            GoonKingArt::Idle
        );
        assert_eq!(
            goon_king_art_for(EnemyCue::Telegraph, Some(EnemyAttackPattern::Charge), false,),
            GoonKingArt::Charge
        );
        assert_eq!(
            goon_king_art_for(
                EnemyCue::Attack,
                Some(EnemyAttackPattern::TissueSpiral),
                false,
            ),
            GoonKingArt::Volley
        );
        assert_eq!(
            goon_king_art_for(EnemyCue::Recover, None, false),
            GoonKingArt::Recover
        );
        assert_eq!(
            goon_king_art_for(
                EnemyCue::Attack,
                Some(EnemyAttackPattern::TissueSpiral),
                true,
            ),
            GoonKingArt::PhaseTwo
        );
    }

    #[test]
    fn goon_king_whole_sprite_poses_are_bounded() {
        for phase_two in [false, true] {
            for (cue, pattern) in [
                (EnemyCue::Chase, None),
                (EnemyCue::Telegraph, Some(EnemyAttackPattern::TissueSpiral)),
                (EnemyCue::Attack, Some(EnemyAttackPattern::TissueSpiral)),
                (EnemyCue::Recover, None),
            ] {
                let pose = goon_king_pose(cue, pattern, -Vec2::X, phase_two, 1);
                assert!(pose.offset.abs().max_element() <= 4.0);
                assert!(pose.rotation.abs() <= 0.08);
                assert!(pose.scale.min_element() >= 0.9);
                assert!(pose.scale.max_element() <= 1.1);
            }
        }
    }

    #[test]
    fn boss_projectile_art_changes_without_changing_collision_size() {
        let pickleball = enemy_projectile_visual(EnemyArchetype::DinkTank);
        let tissue = enemy_projectile_visual(EnemyArchetype::GoonKing);

        assert_eq!(pickleball.size, Vec2::splat(12.0));
        assert_eq!(tissue.size, Vec2::new(14.0, 8.0));
        assert_ne!(pickleball.color, tissue.color);
        assert_eq!(ENEMY_PROJECTILE_SIZE, Vec2::splat(12.0));
    }

    #[test]
    fn boss_barks_remain_pixel_snapped_and_inside_the_readable_lane() {
        assert_eq!(
            boss_bark_position(Vec2::new(12.4, -20.6)),
            Vec2::new(12.0, 57.0)
        );
        assert_eq!(
            boss_bark_position(Vec2::splat(10_000.0)),
            Vec2::new(370.0, 235.0)
        );
        assert_eq!(
            boss_bark_position(Vec2::splat(-10_000.0)),
            Vec2::new(-370.0, -250.0)
        );
    }

    #[test]
    fn pillar_rooms_connect_all_doors_player_start_and_center_reward() {
        use std::collections::{BTreeSet, VecDeque};

        for template in [RoomTemplate::TwinPillars, RoomTemplate::BossArena] {
            let obstacles = room_obstacle_layout(template)
                .into_iter()
                .map(|(center, size)| RoomObstacle { center, size })
                .collect::<Vec<_>>();
            let mut reached = BTreeSet::from([(0_i32, 0_i32)]);
            let mut frontier = VecDeque::from([(0_i32, 0_i32)]);
            while let Some((x, y)) = frontier.pop_front() {
                for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let next = (x + dx, y + dy);
                    let position = Vec2::new(next.0 as f32, next.1 as f32) * 20.0;
                    if next.0.abs() > 26
                        || next.1.abs() > 13
                        || obstacles
                            .iter()
                            .any(|obstacle| entity_overlaps(position, PLAYER_SIZE, *obstacle))
                    {
                        continue;
                    }
                    if reached.insert(next) {
                        frontier.push_back(next);
                    }
                }
            }
            for destination in [(0, 13), (0, -13), (26, 0), (-26, 0), (-13, 0)] {
                assert!(
                    reached.contains(&destination),
                    "{template:?}: {destination:?}"
                );
            }
        }
    }

    #[test]
    fn partner_arm_hits_stop_at_cover_and_miss_outside_the_announced_lane() {
        let preview = EnemyAttackPreview {
            pattern: EnemyAttackPattern::BoundarySweep,
            direction: Vec2::X,
            progress: 1.0,
            maximum_distance: 260.0,
            spread_radians: 0.6,
        };
        assert!(partner_attack_hits(
            Vec2::ZERO,
            Vec2::new(180.0, 0.0),
            preview,
            &[]
        ));
        assert!(!partner_attack_hits(
            Vec2::ZERO,
            Vec2::new(180.0, 50.0),
            preview,
            &[]
        ));
        assert!(!partner_attack_hits(
            Vec2::ZERO,
            Vec2::new(180.0, 0.0),
            preview,
            &[RoomObstacle {
                center: Vec2::new(100.0, 0.0),
                size: Vec2::splat(40.0)
            }]
        ));
        assert!(!partner_attack_hits(
            Vec2::ZERO,
            -Vec2::X * 10.0,
            preview,
            &[]
        ));
    }

    #[test]
    fn shield_absorbs_one_hit_preserves_knockback_and_consumes_piercing_budget() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = checkpoint_test_app(SaveJournal::at(directory.path()));
        app.init_resource::<CombatRound>()
            .init_resource::<CameraShake>()
            .init_resource::<CombatFeedbackQueue>()
            .init_resource::<BossBarkQueue>()
            .init_resource::<ItemVisualLibrary>()
            .add_systems(Update, resolve_projectile_hits);
        let enemy = |brain, slot| TestEnemy {
            brain,
            encounter_slot: slot,
            health: 12,
            max_health: 12,
            size: ENEMY_SIZE,
            intent: EnemyIntent::IDLE,
            hit_flash_remaining: 0.0,
            knockback: Vec2::ZERO,
            infected: false,
            stagger_remaining: 0.0,
            support: support::SupportState::default(),
            shield_source: None,
            broken_shield_source: None,
        };
        let source = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::affirmation_dispenser(), 1),
                Transform::default(),
            ))
            .id();
        let target = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::lunger(), 0),
                Transform::from_xyz(100.0, 0.0, 0.0),
            ))
            .id();
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .shield_source = Some(source);
        let shot = app
            .world_mut()
            .spawn((
                Projectile {
                    velocity: Vec2::X * 500.0,
                    remaining_seconds: 1.5,
                    ricochets: 0,
                    pierces: 1,
                    hit_enemies: [None; 2],
                    knockback_multiplier: 1.0,
                },
                Transform::from_xyz(90.0, 0.0, 0.0),
            ))
            .id();
        app.update();
        let client = app.world().get::<TestEnemy>(target).unwrap();
        assert_eq!(client.health, 12);
        assert!(client.knockback.x > 0.0);
        assert_eq!(client.shield_source, None);
        assert_eq!(client.broken_shield_source, Some(source));
        assert_eq!(app.world().get::<Projectile>(shot).unwrap().pierces, 0);
        app.update();
        assert_eq!(app.world().get::<TestEnemy>(target).unwrap().health, 12);
        let second = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::lunger(), 2),
                Transform::from_xyz(200.0, 0.0, 0.0),
            ))
            .id();
        app.world_mut()
            .get_mut::<Transform>(shot)
            .unwrap()
            .translation
            .x = 190.0;
        app.update();
        assert_eq!(app.world().get::<TestEnemy>(second).unwrap().health, 11);
        assert!(app.world().get::<Projectile>(shot).is_none());
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .shield_source = Some(source);
        app.world_mut().get_mut::<TestEnemy>(source).unwrap().health = 0;
        app.update();
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            None
        );
    }

    fn checkpoint_test_app(journal: SaveJournal) -> App {
        let mut app = App::new();
        let mut run = RunSession::new(91, None);
        run.earned_credits = 7;
        app.insert_resource(RunWorld(run))
            .insert_resource(PlayerItems {
                equipment: Equipment::default(),
                inspect_open: false,
            })
            .insert_resource(SaveRuntime {
                journal,
                generation: 0,
                has_continue: false,
                last_seed: None,
                error: None,
                profile: progression::Profile::default(),
            })
            .init_resource::<CombatLab>()
            .init_resource::<CheckpointRequest>()
            .add_systems(Update, persist_requested_checkpoint);
        app.world_mut().spawn((
            Player {
                base_max_health: 5,
                health: 5,
                max_health: 5,
                dash_direction: Vec2::ZERO,
                dash_remaining: 0.0,
                dash_cooldown_remaining: 0.0,
                attack_cooldown_remaining: 0.0,
                invulnerability_remaining: 0.0,
                knockback: Vec2::ZERO,
                sleep_remaining: 0.0,
                aim_sway_phase: 0.0,
                aim_sway_intensity: 0.0,
            },
            Transform::from_translation(PLAYER_START.extend(1.0)),
        ));
        app
    }

    #[test]
    fn protective_charge_ignores_dodges_absorbs_one_hit_and_persists_consumption() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let mut app = checkpoint_test_app(journal.clone());
        app.init_resource::<CameraShake>()
            .init_resource::<CombatFeedbackQueue>()
            .add_systems(Update, damage_player.before(persist_requested_checkpoint));
        app.world_mut().resource_mut::<RunWorld>().protective_charge = true;
        let mut query = app.world_mut().query_filtered::<Entity, With<Player>>();
        let player = query.single(app.world()).unwrap();
        for _ in 0..2 {
            app.world_mut().spawn((
                EnemyProjectile {
                    velocity: Vec2::X,
                    remaining_seconds: 2.0,
                },
                Transform::from_translation(PLAYER_START.extend(0.7)),
            ));
        }
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .dash_remaining = 0.2;
        app.update();
        assert!(app.world().resource::<RunWorld>().protective_charge);
        {
            let mut player = app.world_mut().get_mut::<Player>(player).unwrap();
            player.dash_remaining = 0.0;
            player.invulnerability_remaining = 0.5;
        }
        app.update();
        assert!(app.world().resource::<RunWorld>().protective_charge);
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .invulnerability_remaining = 0.0;
        app.update();
        assert!(!app.world().resource::<RunWorld>().protective_charge);
        let protected = app.world().get::<Player>(player).unwrap();
        assert_eq!(protected.health, 5);
        assert_eq!(protected.knockback, Vec2::ZERO);
        assert_eq!(protected.invulnerability_remaining, 0.75);
        assert_eq!(app.world().resource::<RunWorld>().stats.damage_taken, 0);
        let SaveRecord::Active(saved) = journal.load().unwrap().unwrap().record else {
            panic!("active protection checkpoint");
        };
        assert!(!saved.run.protective_charge);
        assert_eq!(saved.player_health, 5);
        app.update();
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .invulnerability_remaining = 0.0;
        app.update();
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 4);
        assert_eq!(app.world().resource::<RunWorld>().stats.damage_taken, 1);
    }

    #[test]
    fn death_in_the_center_uses_the_normal_terminal_journal_path() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let mut app = checkpoint_test_app(journal.clone());
        connection::prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            connection::ConnectionStage::Support,
        );
        app.init_resource::<CameraShake>()
            .init_resource::<CombatFeedbackQueue>()
            .add_systems(Update, damage_player.before(persist_requested_checkpoint));
        let mut players = app.world_mut().query::<&mut Player>();
        players.single_mut(app.world_mut()).unwrap().health = 1;
        app.world_mut().spawn((
            EnemyProjectile {
                velocity: Vec2::X,
                remaining_seconds: 1.0,
            },
            Transform::from_translation(PLAYER_START.extend(0.7)),
        ));
        app.update();
        assert_eq!(app.world().resource::<RunWorld>().phase, RunPhase::Defeated);
        assert!(matches!(
            journal.load().unwrap().unwrap().record,
            SaveRecord::Inactive { .. }
        ));
    }

    #[test]
    fn automatic_shoves_preserve_protection_and_pause_with_the_simulation() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = checkpoint_test_app(SaveJournal::at(directory.path()));
        connection::prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            connection::ConnectionStage::Diverted,
        );
        app.world_mut().resource_mut::<RunWorld>().protective_charge = true;
        app.init_resource::<connection::ConnectionRuntime>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<HitStop>()
            .insert_resource(GameScreen::Gameplay)
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                FixedUpdate,
                automatic_trainer::tick_automatic_trainer
                    .run_if(gameplay_simulation_active)
                    .run_if(combat_not_stopped),
            );
        let mut query = app.world_mut().query_filtered::<Entity, With<Player>>();
        let player = query.single(app.world()).unwrap();
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .dash_remaining = 0.1;
        for _ in 0..240 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(
            app.world().get::<Player>(player).unwrap().knockback,
            Vec2::ZERO
        );
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .dash_remaining = 0.0;
        app.world_mut()
            .resource_mut::<connection::ConnectionRuntime>()
            .automatic = default();
        let before = app
            .world()
            .resource::<connection::ConnectionRuntime>()
            .clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..300 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(
            *app.world().resource::<connection::ConnectionRuntime>(),
            before
        );
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..300 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(
            *app.world().resource::<connection::ConnectionRuntime>(),
            before
        );
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        for _ in 0..240 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        let pushed = app.world().get::<Player>(player).unwrap();
        assert!(pushed.knockback.x < 0.0);
        assert_eq!(pushed.health, 5);
        assert!(app.world().resource::<RunWorld>().protective_charge);
    }

    #[test]
    fn projectile_kills_checkpoint_the_interlude_roster_without_touching_the_boss_room() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let mut app = checkpoint_test_app(journal.clone());
        {
            let mut run = app.world_mut().resource_mut::<RunWorld>();
            let boss = run
                .map
                .iter()
                .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(position))
                .unwrap();
            run.map.set_current_for_test(boss);
            run.defeat_current_enemy(0);
            run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed);
            connection::prepare_preview(&mut run, connection::ConnectionStage::Support);
        }
        let map = app.world().resource::<RunWorld>().map.clone();
        let earnings = app.world().resource::<RunWorld>().earned_credits;
        app.init_resource::<CombatRound>()
            .init_resource::<CameraShake>()
            .init_resource::<CombatFeedbackQueue>()
            .init_resource::<BossBarkQueue>()
            .init_resource::<ItemVisualLibrary>()
            .init_resource::<CharacterVisualLibrary>()
            .add_systems(
                Startup,
                |mut commands: Commands,
                 run: Res<RunWorld>,
                 characters: Res<CharacterVisualLibrary>| {
                    connection::spawn_encounter(&mut commands, &run, &characters)
                },
            )
            .add_systems(
                Update,
                resolve_projectile_hits.before(persist_requested_checkpoint),
            );
        app.update();
        let mut enemies = app.world_mut().query::<(&mut TestEnemy, &Transform)>();
        let position = enemies
            .iter_mut(app.world_mut())
            .find_map(|(mut enemy, transform)| {
                (enemy.encounter_slot == 0).then(|| {
                    enemy.health = 1;
                    transform.translation
                })
            })
            .unwrap();
        app.world_mut().spawn((
            Projectile {
                velocity: Vec2::X,
                remaining_seconds: 1.0,
                ricochets: 0,
                pierces: 0,
                hit_enemies: [None; 2],
                knockback_multiplier: 1.0,
            },
            Transform::from_translation(position),
        ));
        app.update();
        assert_eq!(
            app.world()
                .resource::<RunWorld>()
                .connection_progress
                .defeated[2],
            1
        );
        assert_eq!(app.world().resource::<RunWorld>().map, map);
        assert_eq!(app.world().resource::<RunWorld>().earned_credits, earnings);
        let SaveRecord::Active(saved) = journal.load().unwrap().unwrap().record else {
            panic!("active encounter checkpoint");
        };
        assert_eq!(saved.run.connection_progress.defeated[2], 1);
        assert!(saved.run.is_valid_checkpoint());
    }

    #[test]
    fn checkpoint_credit_banking_is_idempotent_and_lab_cannot_persist() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let mut app = checkpoint_test_app(journal.clone());
        for _ in 0..3 {
            app.world_mut().resource_mut::<CheckpointRequest>().active();
            app.update();
        }
        assert_eq!(journal.load().unwrap().unwrap().profile.credits, 7);
        let mut players = app.world_mut().query::<(&Player, &Transform)>();
        let (player, transform) = players.single(app.world()).unwrap();
        let snapshot = CombatLabSnapshot {
            conveyor: default(),
            connection: connection::ConnectionRuntime::default(),
            observation: observation::Observation::default(),
            trainer: trainer::Trainer::default(),
            gratitude: gratitude::GratitudeClock::default(),
            run: app.world().resource::<RunWorld>().0.clone(),
            items: app.world().resource::<PlayerItems>().clone(),
            round: CombatRound::default(),
            player: player.clone(),
            transform: *transform,
            checkpoint: CheckpointRequest::default(),
        };
        app.world_mut().resource_mut::<CombatLab>().snapshot = Some(snapshot);
        app.world_mut().resource_mut::<CombatLab>().current =
            Some(CombatLabEncounter::FulfillmentPod);
        app.world_mut().resource_mut::<RunWorld>().earned_credits = 99;
        app.world_mut().resource_mut::<CheckpointRequest>().active();
        app.update();
        assert_eq!(journal.load().unwrap().unwrap().profile.credits, 7);
        assert_eq!(app.world().resource::<SaveRuntime>().profile.credits, 7);
    }

    #[test]
    fn failed_checkpoint_does_not_mark_credits_as_banked() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("blocked");
        std::fs::write(&path, b"file").unwrap();
        let mut app = checkpoint_test_app(SaveJournal::at(path));
        app.world_mut().resource_mut::<CheckpointRequest>().active();
        app.update();
        assert_eq!(app.world().resource::<RunWorld>().banked_credits, 0);
        assert_eq!(app.world().resource::<SaveRuntime>().profile.credits, 0);
        assert!(app.world().resource::<SaveRuntime>().error.is_some());
    }

    #[test]
    fn pod_scene_reveals_one_partner_and_recovery_purchase_updates_player_once() {
        for encounter in [
            CombatLabEncounter::AccountabilityPartner,
            CombatLabEncounter::RecoveryPod,
            CombatLabEncounter::EmptyWallet,
        ] {
            let directory = tempfile::tempdir().unwrap();
            let mut app = checkpoint_test_app(SaveJournal::at(directory.path()));
            *app.world_mut().resource_mut::<RunWorld>().map.current_mut() = encounter.room();
            app.world_mut().resource_mut::<RunWorld>().tokens =
                if encounter == CombatLabEncounter::EmptyWallet {
                    0
                } else {
                    1
                };
            let mut players = app.world_mut().query::<(&mut Player, &mut Transform)>();
            let (mut player, mut transform) = players.single_mut(app.world_mut()).unwrap();
            player.health = 3;
            transform.translation = (pod_scene::POD_POSITION + Vec2::X * 100.0).extend(1.0);
            app.init_resource::<Time>()
                .init_resource::<ButtonInput<KeyCode>>()
                .init_resource::<CombatRound>()
                .init_resource::<ItemVisualLibrary>()
                .init_resource::<CharacterVisualLibrary>()
                .insert_resource(GameScreen::Gameplay)
                .add_systems(
                    Update,
                    (manage_pods, update_pod_visuals, update_partner_art).chain(),
                );
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(KeyCode::KeyF);
            app.update();
            app.update();
            let run = app.world().resource::<RunWorld>();
            match encounter {
                CombatLabEncounter::AccountabilityPartner => {
                    assert_eq!(run.tokens, 1);
                    assert_eq!(run.map.current().pod.unwrap().state, pod::PodState::Active);
                    let mut enemies = app.world_mut().query::<&TestEnemy>();
                    assert_eq!(enemies.iter(app.world()).count(), 1);
                    assert!(enemies.single(app.world()).unwrap().brain.is_revealing());
                }
                CombatLabEncounter::RecoveryPod => {
                    assert_eq!(run.tokens, 0);
                    assert_eq!(run.map.current().pod.unwrap().state, pod::PodState::Open);
                    assert_eq!(players.single(app.world()).unwrap().0.health, 5);
                }
                _ => {
                    assert_eq!(run.tokens, 0);
                    assert_eq!(run.map.current().pod.unwrap().state, pod::PodState::Sealed);
                }
            }
        }
    }

    #[test]
    fn pod_and_reloaded_reward_positions_stay_clear_of_every_obstacle_layout() {
        for template in [
            RoomTemplate::Open,
            RoomTemplate::CenterBlock,
            RoomTemplate::TwinPillars,
            RoomTemplate::SplitLane,
        ] {
            for (center, size) in room_obstacle_layout(template) {
                assert!(!overlaps(
                    pod_scene::POD_POSITION,
                    Vec2::new(88.0, 70.0),
                    center,
                    size
                ));
                assert!(!overlaps(
                    pod_scene::POD_POSITION + Vec2::new(100.0, 0.0),
                    PLAYER_SIZE,
                    center,
                    size
                ));
            }
        }
    }

    #[test]
    fn piercing_shots_hit_two_distinct_enemies_without_repeated_overlap_damage() {
        let mut world = World::new();
        let first = world.spawn_empty().id();
        let second = world.spawn_empty().id();
        let third = world.spawn_empty().id();
        let mut shot = Projectile {
            velocity: Vec2::X,
            remaining_seconds: 1.5,
            ricochets: 0,
            pierces: 1,
            hit_enemies: [None; 2],
            knockback_multiplier: 1.0,
        };
        assert_eq!(shot.register_hit(first), Some(false));
        assert_eq!(shot.register_hit(first), None);
        assert_eq!(shot.register_hit(second), Some(true));
        assert_eq!(shot.register_hit(third), None);
    }

    #[test]
    fn slams_require_a_blocked_charge_or_strong_shove_and_cannot_refresh_stagger() {
        let obstacle = RoomObstacle {
            center: Vec2::ZERO,
            size: Vec2::splat(80.0),
        };
        let origin = Vec2::new(-70.0, 0.0);
        let mut enemy = TestEnemy {
            support: support::SupportState::default(),
            shield_source: None,
            broken_shield_source: None,
            encounter_slot: 0,
            health: 12,
            max_health: 12,
            size: ENEMY_SIZE,
            brain: EnemyBrain::lunger(),
            intent: EnemyIntent {
                can_damage: true,
                ..EnemyIntent::IDLE
            },
            hit_flash_remaining: 0.0,
            knockback: Vec2::ZERO,
            infected: false,
            stagger_remaining: 0.0,
        };
        assert!(enemy_wall_slam(
            &enemy,
            origin,
            Vec2::X * 15.0,
            0.05,
            &[obstacle]
        ));
        assert!(!enemy_wall_slam(&enemy, origin, Vec2::X * 15.0, 0.05, &[]));
        enemy.intent.can_damage = false;
        assert!(!enemy_wall_slam(
            &enemy,
            origin,
            Vec2::X * 15.0,
            0.05,
            &[obstacle]
        ));
        enemy.knockback = Vec2::X * 280.0;
        assert!(enemy_wall_slam(
            &enemy,
            origin,
            Vec2::ZERO,
            0.05,
            &[obstacle]
        ));
        enemy.stagger_remaining = 0.1;
        assert!(!enemy_wall_slam(
            &enemy,
            origin,
            Vec2::ZERO,
            0.05,
            &[obstacle]
        ));
    }

    #[test]
    fn pillar_cover_blocks_sight_and_projectiles_and_leaves_boss_spawn_clear() {
        for template in [RoomTemplate::TwinPillars, RoomTemplate::BossArena] {
            for (center, size) in room_obstacle_layout(template) {
                let start = center - Vec2::X * (size.x * 0.5 + 100.0);
                let end = center + Vec2::X * (size.x * 0.5 + 100.0);
                assert!(!has_line_of_sight(
                    start,
                    end,
                    &[NavigationObstacle { center, size }]
                ));
                let distance = predicted_attack_distance(
                    start,
                    Vec2::X,
                    1000.0,
                    6.0,
                    &[RoomObstacle { center, size }],
                );
                assert!((distance - 94.0).abs() < 0.001);
                assert!(!overlaps(
                    encounter_spawn_position(template, 0),
                    BOSS_SIZE,
                    center,
                    size,
                ));
            }
        }
    }

    #[test]
    fn authored_encounter_spawns_do_not_overlap_room_obstacles() {
        for template in [
            RoomTemplate::Open,
            RoomTemplate::CenterBlock,
            RoomTemplate::TwinPillars,
            RoomTemplate::SplitLane,
            RoomTemplate::BossArena,
        ] {
            let obstacles = room_obstacle_layout(template);
            for slot in 0..4 {
                let position = encounter_spawn_position(template, slot);
                if template != RoomTemplate::BossArena {
                    for direction in RoomDirection::ALL {
                        assert!(position.distance(room_entry_position(direction)) >= 140.0);
                    }
                    for previous in 0..slot {
                        assert!(!overlaps(
                            position,
                            ENEMY_SIZE,
                            encounter_spawn_position(template, previous),
                            ENEMY_SIZE
                        ));
                    }
                }
                assert!(
                    obstacles
                        .iter()
                        .all(|(center, size)| !overlaps(position, ENEMY_SIZE, *center, *size))
                );
            }
        }
    }

    #[test]
    fn floor_one_landmarks_stay_inside_rooms_and_clear_of_authored_obstacles() {
        for seed in 0..64 {
            let run = RunSession::new(seed, None);
            for placement in floor_landmarks(&run.map, seed, 1) {
                let position = Vec2::new(
                    f32::from(placement.position[0]),
                    f32::from(placement.position[1]),
                );
                let room = run.map.room(placement.room).expect("landmark room exists");
                assert!(position.x.abs() + 48.0 <= ROOM_HALF_SIZE.x);
                assert!(position.y.abs() + 48.0 <= ROOM_HALF_SIZE.y);
                for (center, size) in room_obstacle_layout(room.template) {
                    assert!(!overlaps(position, Vec2::splat(96.0), center, size));
                }
            }
        }
    }

    #[test]
    fn companion_context_is_canonical_and_choice_mapping_is_typed() {
        let mut run = RunSession::new(42, None);
        let boss = run
            .map
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(position))
            .expect("boss room");
        run.map.set_current_for_test(boss);
        let request = reflection_companion_request(&run).expect("approved boss context");
        assert_eq!(request.boss, "dink_tank");
        assert_eq!(request.floor_number, 1);
        assert_eq!(request.avoidance_label, "I'M JUST HERE FOR PICKLEBALL.");
        assert_eq!(
            companion_run_choice(CompanionChoice::HideBehindHobby),
            BossReflectionChoice::HideBehindHobby
        );
        assert_eq!(
            companion_run_choice(CompanionChoice::AdmitNeed),
            BossReflectionChoice::AdmitNeed
        );
    }

    #[test]
    fn enemy_separation_is_deterministic_for_exact_overlap() {
        let positions = [(0, Vec2::ZERO), (1, Vec2::ZERO)];

        assert_eq!(
            enemy_separation_direction(0, Vec2::ZERO, &positions),
            -Vec2::X
        );
        assert_eq!(
            enemy_separation_direction(1, Vec2::ZERO, &positions),
            Vec2::X
        );
    }

    #[test]
    fn newly_displayed_bark_receives_its_full_timer() {
        let mut dialogue = GameDialogue::default();
        dialogue
            .director
            .queue_once(developer_bark_id())
            .expect("fixture bark exists");

        dialogue.sync_displayed_node();

        assert_eq!(dialogue.bark_remaining, BARK_DURATION);
        assert_eq!(dialogue.director.active_mode(), Some(DialogueMode::Bark));
    }

    #[test]
    fn hit_stop_refreshes_without_stacking_and_remains_bounded() {
        let mut hit_stop = HitStop::default();
        hit_stop.request(NORMAL_HIT_STOP);
        hit_stop.request(NORMAL_HIT_STOP);
        assert_eq!(hit_stop.remaining, NORMAL_HIT_STOP);

        hit_stop.request(10.0);
        assert_eq!(hit_stop.remaining, MAX_HIT_STOP);
    }

    #[test]
    fn feedback_directions_are_deterministic_and_normalized() {
        let first = deterministic_feedback_direction(42, 2, 7, Vec2::X, false);
        let second = deterministic_feedback_direction(42, 2, 7, Vec2::X, false);
        assert_eq!(first, second);
        assert!((first.length() - 1.0).abs() < 0.0001);

        let different = deterministic_feedback_direction(43, 2, 7, Vec2::X, false);
        assert_ne!(first, different);
    }

    #[test]
    fn feedback_entity_budget_is_hard_capped() {
        assert_eq!(available_feedback_budget(0), MAX_FEEDBACK_ENTITIES);
        assert_eq!(available_feedback_budget(MAX_FEEDBACK_ENTITIES - 1), 1);
        assert_eq!(available_feedback_budget(MAX_FEEDBACK_ENTITIES), 0);
        assert_eq!(available_feedback_budget(MAX_FEEDBACK_ENTITIES + 50), 0);
    }

    #[test]
    fn feedback_message_queue_is_bounded() {
        let mut queue = CombatFeedbackQueue::default();
        let feedback = CombatFeedback {
            kind: CombatFeedbackKind::Impact,
            position: Vec2::ZERO,
            direction: Vec2::X,
            palette: FeedbackPalette::Lunger,
            seed: 1,
        };
        for _ in 0..MAX_FEEDBACK_MESSAGES + 20 {
            queue.push(feedback);
        }
        assert_eq!(queue.pending.len(), MAX_FEEDBACK_MESSAGES);
    }
}
