//! The facility's performance. All inputs are observations; all outputs are poses or sounds.
use super::*;
use crate::audio::CenterSound;
use crate::connection::ConnectionStage;
use crate::connection_presentation::{PresentationClock, quiet};

const ASSEMBLY: f32 = 1.8;
const TREATMENT: f32 = 2.2;
const INSPECTION: f32 = 1.5;
pub(super) const SHUTDOWN: f32 = 2.8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Input {
    pub stage: ConnectionStage,
    pub pending: bool,
    pub claimed: bool,
    pub protected: bool,
    pub inspections: u8,
    pub detour: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Performance {
    previous: Option<Input>,
    pub(super) activation: f32,
    pub(super) assembly: f32,
    pub(super) treatment: f32,
    pub(super) inspection: f32,
    pub(super) shutdown: f32,
    interrupted_alignment: f32,
}

fn crosses(before: f32, after: f32, threshold: f32) -> bool {
    before > threshold && after <= threshold
}

impl Performance {
    pub(super) fn rehearse(&mut self, stage: ConnectionStage) {
        if stage == ConnectionStage::DetourReward {
            self.treatment = TREATMENT;
        }
        if stage == ConnectionStage::Approach {
            self.shutdown = SHUTDOWN;
            self.interrupted_alignment = 0.66;
        }
    }
    pub(super) fn observe(&mut self, input: Input, delta: f32) -> Vec<CenterSound> {
        let mut cues = Vec::new();
        let delta = delta.max(0.0);
        let before = self.clone();
        self.activation = (self.activation - delta).max(0.0);
        self.assembly = (self.assembly - delta).max(0.0);
        self.treatment = (self.treatment - delta).max(0.0);
        self.inspection = (self.inspection - delta).max(0.0);
        self.shutdown = (self.shutdown - delta).max(0.0);
        let Some(previous) = self.previous.replace(input) else {
            return cues;
        };
        if input.stage != previous.stage || input.pending && !previous.pending {
            self.activation = 1.2;
        }
        if input.stage == ConnectionStage::Readiness && previous.stage != input.stage {
            self.assembly = ASSEMBLY;
            cues.push(CenterSound::Network);
        }
        if input.claimed && !previous.claimed && input.protected {
            self.treatment = TREATMENT;
        }
        // Never finish a ceremony that implies ownership after the hit consumed it.
        if !input.protected || quiet(input.stage) {
            self.treatment = 0.0;
        }
        if input.inspections > previous.inspections && input.stage == ConnectionStage::Readiness {
            self.inspection = INSPECTION;
        }
        if quiet(input.stage) && !quiet(previous.stage) {
            self.interrupted_alignment = alignment(previous.inspections, before.inspection);
            self.shutdown = SHUTDOWN;
            self.assembly = 0.0;
            self.inspection = 0.0;
            self.activation = 0.0;
        }
        if matches!(
            input.stage,
            ConnectionStage::Meeting | ConnectionStage::Complete
        ) {
            self.shutdown = 0.0;
        }
        if !quiet(input.stage) {
            if crosses(before.assembly, self.assembly, 0.4) {
                cues.push(CenterSound::Latch);
            }
            if input.protected && crosses(before.treatment, self.treatment, 0.6) {
                cues.push(CenterSound::Receipt);
            }
            if crosses(before.inspection, self.inspection, 0.3) {
                match input.inspections {
                    2 => cues.push(CenterSound::Latch),
                    3 => cues.push(CenterSound::Receipt),
                    _ => {}
                }
            }
        } else if !matches!(
            input.stage,
            ConnectionStage::Meeting | ConnectionStage::Complete
        ) {
            for threshold in [2.1, 1.3, 0.5] {
                if crosses(before.shutdown, self.shutdown, threshold) {
                    cues.push(CenterSound::Vent);
                }
            }
        }
        cues
    }

    pub(super) fn shutdown_progress(&self, stage: ConnectionStage) -> f32 {
        if quiet(stage) {
            1.0 - self.shutdown / SHUTDOWN
        } else {
            0.0
        }
    }
}

fn alignment(inspections: u8, remaining: f32) -> f32 {
    let progress = if remaining > 0.0 {
        1.0 - remaining / INSPECTION
    } else {
        1.0
    };
    let target = match inspections {
        0 | 1 => 0.0,
        2 => 0.35,
        _ => 0.66,
    };
    target * progress
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pose {
    gate: f32,
    stamp: f32,
    receipt: f32,
    treatment: f32,
    applicators: f32,
    trainer_power: f32,
    support_power: f32,
    detour_power: f32,
    network: f32,
    reverse: bool,
}

impl Pose {
    fn sample(input: Input, performance: &Performance, reduced: bool) -> Self {
        use ConnectionStage::*;
        let shutdown = performance.shutdown_progress(input.stage);
        let active_gate = matches!(input.stage, Readiness | Approach | Meeting | Complete);
        let assembly = if performance.assembly > 0.0 {
            1.0 - performance.assembly / ASSEMBLY
        } else {
            1.0
        };
        let gate = if quiet(input.stage) {
            (1.0 - shutdown * 1.8).max(0.0)
        } else if active_gate {
            assembly
        } else {
            0.0
        };
        let stamp = if quiet(input.stage) {
            performance.interrupted_alignment * (1.0 - shutdown * 2.0).max(0.0)
        } else {
            alignment(input.inspections, performance.inspection)
        };
        let treatment = if input.protected && performance.treatment > 0.0 {
            1.0 - performance.treatment / TREATMENT
        } else {
            0.0
        };
        let applicators = if performance.treatment > 0.0 && input.protected {
            (1.0 - (treatment * 2.0 - 1.0).abs()).max(0.0)
        } else {
            0.0
        };
        let trainer_power = if quiet(input.stage) {
            (1.0 - (shutdown - 0.65) * 3.0).clamp(0.0, 1.0)
        } else if input.stage == Reception && !input.pending {
            0.0
        } else {
            1.0
        };
        let support_power = if quiet(input.stage) {
            (1.0 - (shutdown - 0.25) * 4.0).clamp(0.0, 1.0)
        } else if matches!(input.stage, Support | Readiness) {
            1.0
        } else {
            0.0
        };
        let detour_power = if !input.detour && input.stage != Preparation {
            0.0
        } else if quiet(input.stage) {
            (1.0 - (shutdown - 0.45) * 4.0).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let network = if quiet(input.stage) {
            1.0 - shutdown
        } else if performance.activation > 0.0 {
            1.0 - performance.activation / 1.2
        } else if input.stage == Reception && !input.pending {
            0.0
        } else {
            1.0
        };
        let discrete = |value: f32| {
            if reduced {
                if value > 0.0 { 1.0 } else { 0.0 }
            } else {
                (value * 8.0).round() / 8.0
            }
        };
        Self {
            gate: discrete(gate),
            stamp: if reduced { 0.0 } else { stamp },
            receipt: if quiet(input.stage) || input.inspections < 3 {
                0.0
            } else if performance.inspection > 0.0 {
                ((1.0 - performance.inspection / INSPECTION) - 0.6).max(0.0) * 2.5
            } else if input.inspections > 0 {
                1.0
            } else {
                0.0
            },
            treatment,
            applicators: if reduced { 0.0 } else { applicators },
            trainer_power: discrete(trainer_power),
            support_power: discrete(support_power),
            detour_power: discrete(detour_power),
            network: if reduced {
                if quiet(input.stage) {
                    0.0
                } else {
                    network.ceil()
                }
            } else {
                network
            },
            reverse: quiet(input.stage),
        }
    }
}

pub(super) fn input(run: &RunWorld, runtime: &connection::ConnectionRuntime) -> Option<Input> {
    Some(Input {
        stage: run.connection?,
        pending: runtime.pending.is_some(),
        claimed: run.connection_progress.detour_claimed,
        protected: run.protective_charge,
        inspections: run.connection_progress.inspections,
        detour: run.connection_progress.route
            == Some(crate::connection_progress::RouteChoice::Detour),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Showcase {
    Reception,
    Clearance,
    Ready,
    Warning,
    Pulse,
    Recovery,
    Direct,
    Detour,
    Treatment,
    Consumed,
    Assembly,
    InspectionOne,
    InspectionTwo,
    InspectionThree,
    Interrupted,
    Shutdown,
    Settled,
    VistaConcealed,
    VistaHint,
    VistaStart,
    VistaPartial,
    VistaFull,
    VistaAftermath,
    VistaReduced,
}

impl Showcase {
    pub(super) fn parse(argument: &str) -> Option<Self> {
        Some(match argument.strip_prefix("--center-beat=")? {
            "reception" => Self::Reception,
            "clearance" => Self::Clearance,
            "ready" => Self::Ready,
            "warning" => Self::Warning,
            "pulse" => Self::Pulse,
            "recovery" => Self::Recovery,
            "direct" => Self::Direct,
            "detour" => Self::Detour,
            "treatment" => Self::Treatment,
            "consumed" => Self::Consumed,
            "assembly" => Self::Assembly,
            "inspection1" => Self::InspectionOne,
            "inspection2" => Self::InspectionTwo,
            "inspection3" => Self::InspectionThree,
            "interrupted" => Self::Interrupted,
            "shutdown" => Self::Shutdown,
            "settled" => Self::Settled,
            "vista-concealed" => Self::VistaConcealed,
            "vista-hint" => Self::VistaHint,
            "vista-start" => Self::VistaStart,
            "vista-partial" => Self::VistaPartial,
            "vista-full" => Self::VistaFull,
            "vista-aftermath" => Self::VistaAftermath,
            "vista-reduced" => Self::VistaReduced,
            _ => return None,
        })
    }
    pub(super) fn fixture(self) -> CombatLabEncounter {
        match self {
            Self::Direct => CombatLabEncounter::ConnectionSupport,
            Self::Detour => CombatLabEncounter::ConnectionDetour,
            Self::Reception | Self::Clearance | Self::VistaConcealed => {
                CombatLabEncounter::ConnectionFull
            }
            Self::Treatment | Self::Consumed => CombatLabEncounter::ConnectionReward,
            Self::Assembly | Self::InspectionOne | Self::InspectionTwo | Self::InspectionThree => {
                CombatLabEncounter::ConnectionGate
            }
            Self::Interrupted
            | Self::Shutdown
            | Self::Settled
            | Self::VistaStart
            | Self::VistaPartial
            | Self::VistaFull
            | Self::VistaAftermath
            | Self::VistaReduced => CombatLabEncounter::ConnectionApproach,
            _ => CombatLabEncounter::ConnectionPreparation,
        }
    }
    pub(super) fn sample(self, elapsed: f32) -> (Input, Performance) {
        use ConnectionStage::*;
        let mut input = Input {
            stage: Preparation,
            pending: false,
            claimed: false,
            protected: false,
            inspections: 0,
            detour: false,
        };
        let mut performance = Performance::default();
        match self {
            Self::VistaConcealed => input.stage = Reception,
            Self::VistaHint => input.stage = Preparation,
            Self::VistaStart
            | Self::VistaPartial
            | Self::VistaFull
            | Self::VistaAftermath
            | Self::VistaReduced => {
                input.stage = Approach;
                let offset = match self {
                    Self::VistaStart => 0.0,
                    Self::VistaPartial | Self::VistaReduced => 1.8,
                    _ => 4.0,
                };
                performance.shutdown = (SHUTDOWN - offset - elapsed).max(0.0);
            }
            Self::Reception | Self::Clearance => {
                input.stage = Reception;
                input.pending = true;
                performance.activation = if self == Self::Clearance {
                    0.0
                } else {
                    (0.8 - elapsed).max(0.0)
                };
            }
            Self::Ready | Self::Warning | Self::Pulse | Self::Recovery => {
                input.stage = Diverted;
            }
            Self::Direct => {
                input.stage = Support;
                performance.activation = (1.0 - elapsed).max(0.0);
            }
            Self::Detour => {
                input.stage = Detour;
                input.detour = true;
                performance.activation = (1.0 - elapsed).max(0.0);
            }
            Self::Treatment | Self::Consumed => {
                input.stage = DetourReward;
                input.detour = true;
                input.claimed = true;
                input.protected = self == Self::Treatment;
                performance.treatment = if input.protected {
                    (1.5 - elapsed).max(0.0)
                } else {
                    0.0
                };
            }
            Self::Assembly => {
                input.stage = Readiness;
                performance.assembly = (1.2 - elapsed).max(0.0);
            }
            Self::InspectionOne | Self::InspectionTwo | Self::InspectionThree => {
                input.stage = Readiness;
                input.inspections = match self {
                    Self::InspectionOne => 1,
                    Self::InspectionTwo => 2,
                    _ => 3,
                };
                performance.inspection = (1.0 - elapsed).max(0.0);
            }
            Self::Interrupted | Self::Shutdown | Self::Settled => {
                input.stage = Approach;
                input.detour = true;
                performance.shutdown = if self == Self::Settled {
                    0.0
                } else {
                    (SHUTDOWN - 0.2 - elapsed).max(0.0)
                };
                performance.interrupted_alignment = if self == Self::Interrupted {
                    0.42
                } else {
                    0.66
                };
            }
        }
        (input, performance)
    }
    pub(super) fn trainer(self, elapsed: f32) -> Option<automatic_trainer::AutomaticTrainer> {
        use automatic_trainer::AutomaticTrainer::*;
        let ticks = (elapsed * 60.0) as u16;
        Some(match self {
            Self::Ready => Dormant(120u16.saturating_sub(ticks).max(1)),
            Self::Warning => Warning(30u16.saturating_sub(ticks).max(1)),
            Self::Pulse => Recovery(240u16.saturating_sub(ticks).max(1)),
            Self::Recovery => Recovery(120u16.saturating_sub(ticks).max(1)),
            _ => return None,
        })
    }
}

/// CLI-only, explicitly non-canonical pose review. State lives in the snapshotted director.
#[derive(Resource, Default)]
pub(super) struct ShowcaseConfig {
    pub(super) beat: Option<Showcase>,
    pub(super) reduced: bool,
    pub(super) autoplay: bool,
}
impl ShowcaseConfig {
    pub(super) fn from_args() -> Self {
        Self {
            beat: std::env::args().find_map(|arg| Showcase::parse(&arg)),
            reduced: std::env::args()
                .any(|arg| arg == "--center-low-motion" || arg == "--center-beat=vista-reduced"),
            autoplay: std::env::args().any(|arg| arg == "--center-play"),
        }
    }
    pub(super) fn active(&self, lab: &CombatLab) -> Option<Showcase> {
        self.beat
            .filter(|beat| lab.is_active() && lab.current == Some(beat.fixture()))
    }
}

#[derive(SystemParam)]
pub(super) struct SpectacleView<'w> {
    pub(super) run: Res<'w, RunWorld>,
    pub(super) runtime: Res<'w, connection::ConnectionRuntime>,
    pub(super) clock: PresentationClock<'w>,
    pub(super) config: Res<'w, ShowcaseConfig>,
    pub(super) lab: Res<'w, CombatLab>,
}

#[derive(Component)]
pub(super) struct SpectacleRoot;

#[derive(Component)]
pub(super) struct ShowcaseLabel;

#[derive(Clone, Copy)]
enum Part {
    Fixed,
    Conduit { order: f32, branch: u8 },
    GateBracket { side: f32, row: f32 },
    GateSeal { index: u8 },
    GateStamp,
    GateReceipt,
    GateIndicator(u8),
    TreatmentArm { side: f32, row: f32 },
    TreatmentBellows(u8),
    TreatmentReceipt,
    TrainerBellows(u8),
    TrainerShell(f32),
    SupportShutter(f32),
}

#[derive(Component)]
pub(super) struct RigPart {
    kind: Part,
    home: Vec2,
    size: Vec2,
    color: Color,
}

const PURPLE: Color = Color::srgb(0.28, 0.20, 0.32);
const DARK: Color = Color::srgb(0.17, 0.22, 0.20);
const CREAM: Color = Color::srgb(0.72, 0.70, 0.57);
const TISSUE: Color = Color::srgb(0.62, 0.36, 0.42);
const AMBER: Color = Color::srgb(0.87, 0.66, 0.29);
const GATE: Vec2 = Vec2::new(180.0, 100.0);
const TREATMENT_ORIGIN: Vec2 = Vec2::new(-455.0, -176.0);

struct Block {
    position: Vec2,
    size: Vec2,
    color: Color,
    z: f32,
    kind: Part,
}
fn blocks() -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut add = |position: Vec2, size: Vec2, color: Color, z: f32, kind: Part| {
        blocks.push(Block {
            position,
            size,
            color,
            z,
            kind,
        })
    };
    // The trunk lives at the architectural perimeter, with floor-inlaid branches.
    let paths = [
        (Vec2::new(-500.0, 128.0), Vec2::new(180.0, 128.0), 0u8),
        (Vec2::new(-192.0, 128.0), Vec2::new(-192.0, 0.0), 0),
        (Vec2::new(-500.0, 128.0), Vec2::new(-532.0, 128.0), 1),
        (Vec2::new(-532.0, 128.0), Vec2::new(-532.0, -176.0), 1),
        (Vec2::new(-532.0, -176.0), Vec2::new(-515.0, -176.0), 1),
        (Vec2::new(128.0, 128.0), Vec2::new(128.0, -24.0), 2),
        (Vec2::new(128.0, -24.0), Vec2::new(68.0, -24.0), 2),
        (Vec2::new(180.0, 128.0), Vec2::new(180.0, 152.0), 3),
    ];
    for (start, end, branch) in paths {
        let count = ((end - start).length() / 16.0).ceil() as usize;
        for index in 0..=count {
            let position = start.lerp(end, index as f32 / count as f32).round();
            let horizontal = start.y == end.y;
            add(
                position,
                if horizontal {
                    Vec2::new(16.0, 12.0)
                } else {
                    Vec2::new(12.0, 16.0)
                },
                PURPLE,
                -0.43,
                Part::Fixed,
            );
            add(
                position,
                Vec2::splat(4.0),
                TISSUE,
                -0.42,
                Part::Conduit {
                    order: ((position.x + 500.0) / 680.0).clamp(0.0, 1.0),
                    branch,
                },
            );
            if index % 4 == 0 {
                add(
                    position,
                    if horizontal {
                        Vec2::new(4.0, 16.0)
                    } else {
                        Vec2::new(16.0, 4.0)
                    },
                    DARK,
                    -0.41,
                    Part::Fixed,
                );
            }
        }
    }
    // Gate assembly sits behind actors. Only its central stamp is on the solid gate.
    add(GATE, Vec2::new(152.0, 152.0), DARK, -0.35, Part::Fixed);
    add(GATE, Vec2::new(136.0, 136.0), PURPLE, -0.34, Part::Fixed);
    for side in [-1.0, 1.0] {
        for row in [-1.0, 1.0] {
            let home = GATE + Vec2::new(side * 56.0, row * 48.0);
            add(
                home,
                Vec2::new(20.0, 44.0),
                CREAM,
                -0.2,
                Part::GateBracket { side, row },
            );
            add(
                home + Vec2::new(-side * 12.0, row * 16.0),
                Vec2::new(32.0, 12.0),
                CREAM,
                -0.19,
                Part::GateBracket { side, row },
            );
            for step in 0..4 {
                add(
                    GATE + Vec2::new(side * (32.0 + step as f32 * 8.0), row * 24.0),
                    Vec2::new(4.0, 12.0),
                    TISSUE,
                    -0.18,
                    Part::GateBracket { side, row },
                );
            }
        }
    }
    for index in 0..16 {
        let angle = f32::from(index) * std::f32::consts::TAU / 16.0;
        let home = GATE + Vec2::new(angle.cos(), angle.sin()) * 42.0;
        add(
            home.round(),
            Vec2::splat(8.0),
            AMBER,
            -0.1,
            Part::GateSeal { index },
        );
    }
    add(GATE, Vec2::new(20.0, 36.0), CREAM, 0.34, Part::GateStamp);
    add(
        GATE + Vec2::new(0.0, 8.0),
        Vec2::new(12.0, 4.0),
        PURPLE,
        0.35,
        Part::GateStamp,
    );
    add(
        GATE + Vec2::new(0.0, -4.0),
        Vec2::new(4.0, 8.0),
        PURPLE,
        0.35,
        Part::GateStamp,
    );
    add(
        GATE + Vec2::new(0.0, -58.0),
        Vec2::new(20.0, 4.0),
        DARK,
        0.34,
        Part::Fixed,
    );
    add(
        GATE + Vec2::new(0.0, -70.0),
        Vec2::new(12.0, 24.0),
        CREAM,
        0.35,
        Part::GateReceipt,
    );
    for index in 0..3 {
        add(
            GATE + Vec2::new(-24.0 + f32::from(index) * 24.0, 68.0),
            Vec2::new(12.0, 8.0),
            AMBER,
            -0.1,
            Part::GateIndicator(index),
        );
    }
    // Protection's procedural housing: padded fittings, applicators, receipt slot.
    add(
        TREATMENT_ORIGIN,
        Vec2::new(120.0, 120.0),
        DARK,
        -0.35,
        Part::Fixed,
    );
    add(
        TREATMENT_ORIGIN,
        Vec2::new(104.0, 112.0),
        PURPLE,
        -0.34,
        Part::Fixed,
    );
    add(
        TREATMENT_ORIGIN,
        Vec2::new(56.0, 72.0),
        Color::srgb(0.36, 0.40, 0.32),
        -0.33,
        Part::Fixed,
    );
    for side in [-1.0, 1.0] {
        for row in [-1.0, 1.0] {
            add(
                TREATMENT_ORIGIN + Vec2::new(side * 44.0, row * 28.0),
                Vec2::new(24.0, 8.0),
                CREAM,
                -0.16,
                Part::TreatmentArm { side, row },
            );
            add(
                TREATMENT_ORIGIN + Vec2::new(side * 32.0, row * 28.0),
                Vec2::new(8.0, 16.0),
                TISSUE,
                -0.15,
                Part::TreatmentArm { side, row },
            );
        }
    }
    for index in 0..5 {
        add(
            TREATMENT_ORIGIN + Vec2::new(-24.0 + f32::from(index) * 12.0, 48.0),
            Vec2::new(8.0, 16.0),
            TISSUE,
            -0.1,
            Part::TreatmentBellows(index),
        );
    }
    add(
        TREATMENT_ORIGIN + Vec2::new(0.0, -54.0),
        Vec2::new(20.0, 4.0),
        DARK,
        -0.15,
        Part::Fixed,
    );
    add(
        TREATMENT_ORIGIN + Vec2::new(0.0, -60.0),
        Vec2::new(12.0, 12.0),
        CREAM,
        -0.14,
        Part::TreatmentReceipt,
    );
    // Trainer casing is mounted on the partition; wider backing is background only.
    add(
        Vec2::new(-160.0, 0.0),
        Vec2::new(64.0, 120.0),
        DARK,
        -0.35,
        Part::Fixed,
    );
    for side in [-1.0, 1.0] {
        add(
            Vec2::new(-160.0, side * 44.0),
            Vec2::new(40.0, 24.0),
            CREAM,
            0.31,
            Part::TrainerShell(side),
        );
    }
    for index in 0..6 {
        add(
            Vec2::new(-172.0, -30.0 + f32::from(index) * 12.0),
            Vec2::new(16.0, 8.0),
            TISSUE,
            0.31,
            Part::TrainerBellows(index),
        );
    }
    // Recessed support manifold above the encounter, outside its cover footprint.
    add(
        Vec2::new(32.0, -24.0),
        Vec2::new(72.0, 32.0),
        PURPLE,
        -0.3,
        Part::Fixed,
    );
    for side in [-1.0, 1.0] {
        add(
            Vec2::new(32.0 + side * 16.0, -24.0),
            Vec2::new(28.0, 24.0),
            CREAM,
            -0.2,
            Part::SupportShutter(side),
        );
    }
    blocks
}

pub(super) fn render_spectacle(
    mut commands: Commands,
    view: SpectacleView,
    roots: Query<Entity, With<SpectacleRoot>>,
    mut parts: Query<(&RigPart, &mut Transform, &mut Sprite, &mut Visibility)>,
    mut labels: Query<&mut Text2d, With<ShowcaseLabel>>,
) {
    let SpectacleView {
        run,
        runtime,
        clock,
        config,
        lab,
    } = view;
    let Some(mut input) = input(&run, &runtime)
        .filter(|_| matches!(*clock.screen, GameScreen::Gameplay | GameScreen::Paused))
    else {
        for entity in &roots {
            commands.entity(entity).despawn();
        }
        return;
    };
    let showcase = config.active(&lab);
    let sampled = showcase.map(|beat| beat.sample(runtime.presentation.showcase_time));
    let performance = if let Some((sample_input, performance)) = &sampled {
        input = *sample_input;
        performance
    } else {
        &runtime.presentation.performance
    };
    let pose = Pose::sample(
        input,
        performance,
        !clock.accessibility.flashes_enabled || showcase.is_some() && config.reduced,
    );
    for mut text in &mut labels {
        text.0 = showcase.map_or_else(String::new, |beat| {
            format!(
                "POSE REVIEW [NON-CANONICAL] {beat:?} - N step 0.2s - P play/pause - R reset{}",
                if config.reduced { " - LOW MOTION" } else { "" }
            )
        });
    }
    if roots.is_empty() {
        commands
            .spawn((SpectacleRoot, Transform::default(), Visibility::Visible))
            .with_children(|parent| {
                parent.spawn((
                    ShowcaseLabel,
                    Text2d::new(""),
                    TextFont {
                        font_size: FontSize::Px(10.0),
                        ..default()
                    },
                    TextColor(CREAM),
                    Transform::from_xyz(0.0, -302.0, 2.0),
                ));
                for block in blocks() {
                    parent.spawn((
                        RigPart {
                            kind: block.kind,
                            home: block.position,
                            size: block.size,
                            color: block.color,
                        },
                        Sprite::from_color(block.color, block.size),
                        Transform::from_translation(block.position.extend(block.z)),
                        Visibility::Hidden,
                    ));
                }
            });
    }
    for (part, mut transform, mut sprite, mut visibility) in &mut parts {
        *visibility = Visibility::Visible;
        transform.translation.x = part.home.x;
        transform.translation.y = part.home.y;
        sprite.custom_size = Some(part.size);
        sprite.color = part.color;
        match part.kind {
            Part::Fixed => {}
            Part::Conduit { order, branch } => {
                let power = match branch {
                    1 => pose.detour_power,
                    2 => pose.support_power,
                    3 => pose.gate,
                    _ => pose.trainer_power,
                };
                let lit = power > 0.0 && order <= pose.network;
                sprite.color = if lit {
                    if pose.reverse { TISSUE } else { AMBER }
                } else {
                    Color::srgb(0.35, 0.29, 0.34)
                };
            }
            Part::GateBracket { side, row } => {
                transform.translation.x += (side * (1.0 - pose.gate) * 12.0).round();
                transform.translation.y += (row * (1.0 - pose.gate) * 8.0).round();
                if pose.gate == 0.0 {
                    sprite.color = PURPLE;
                }
            }
            Part::GateSeal { index } => {
                let angle = f32::from(index) * std::f32::consts::TAU / 16.0;
                let radius = 42.0 - pose.stamp * 12.0;
                transform.translation.x = (GATE.x + angle.cos() * radius).round();
                transform.translation.y = (GATE.y + angle.sin() * radius).round();
                sprite.color = if pose.gate > f32::from(index) / 16.0 {
                    AMBER
                } else {
                    PURPLE
                };
            }
            Part::GateStamp => {
                transform.translation.y -= (pose.stamp * 16.0).round();
                sprite.color = if pose.gate > 0.0 { part.color } else { PURPLE };
            }
            Part::GateReceipt => {
                sprite.custom_size = Some(Vec2::new(12.0, (24.0 * pose.receipt).round().max(1.0)));
                if pose.receipt == 0.0 {
                    *visibility = Visibility::Hidden;
                }
            }
            Part::GateIndicator(index) => {
                sprite.color = if input.inspections > index && !quiet(input.stage) {
                    AMBER
                } else {
                    DARK
                };
            }
            Part::TreatmentArm { side, row } => {
                transform.translation.x -= (side * pose.applicators * 16.0).round();
                transform.translation.y -= (row * pose.applicators * 8.0).round();
                if pose.detour_power == 0.0 {
                    sprite.color = PURPLE;
                }
            }
            Part::TreatmentBellows(index) => {
                let stagger = (pose.treatment * 5.0 - f32::from(index)).clamp(0.0, 1.0);
                sprite.custom_size = Some(Vec2::new(8.0, 8.0 + (stagger * 8.0).round()));
                if pose.detour_power == 0.0 {
                    sprite.color = PURPLE;
                }
            }
            Part::TreatmentReceipt => {
                if !input.claimed || quiet(input.stage) {
                    *visibility = Visibility::Hidden;
                }
            }
            Part::TrainerShell(side) => {
                transform.translation.y += (side * pose.trainer_power * 12.0).round();
            }
            Part::TrainerBellows(index) => {
                let automatic = showcase
                    .and_then(|beat| beat.trainer(runtime.presentation.showcase_time))
                    .unwrap_or(runtime.automatic);
                let pressure = match automatic {
                    automatic_trainer::AutomaticTrainer::Dormant(left) => {
                        1.0 - f32::from(left) / 180.0
                    }
                    automatic_trainer::AutomaticTrainer::Warning(_) => 1.0,
                    automatic_trainer::AutomaticTrainer::Recovery(left) => f32::from(left) / 240.0,
                    _ => 0.0,
                };
                let pressure = if clock.accessibility.flashes_enabled
                    && !(showcase.is_some() && config.reduced)
                {
                    pressure
                } else {
                    0.0
                };
                sprite.custom_size = Some(Vec2::new(
                    8.0 + (pressure * 12.0).round(),
                    if index % 2 == 0 { 8.0 } else { 4.0 },
                ));
                if pose.trainer_power == 0.0 {
                    sprite.color = PURPLE;
                }
            }
            Part::SupportShutter(side) => {
                transform.translation.x += (side * pose.support_power * 12.0).round();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state(stage: ConnectionStage) -> Input {
        Input {
            stage,
            pending: false,
            claimed: false,
            protected: false,
            inspections: 0,
            detour: false,
        }
    }

    #[test]
    fn clearance_holds_without_replaying_activation_or_implying_commit() {
        let mut performance = Performance::default();
        let mut input = state(ConnectionStage::Reception);
        assert!(performance.observe(input, 0.0).is_empty());
        input.pending = true;
        performance.observe(input, 0.0);
        for _ in 0..1000 {
            assert!(performance.observe(input, 0.1).is_empty());
        }
        assert_eq!(performance.activation, 0.0);
        let pose = Pose::sample(input, &performance, false);
        assert_eq!(pose.gate, 0.0);
        assert_eq!(pose.trainer_power, 1.0);
        assert_eq!(input.stage, ConnectionStage::Reception);
        input.stage = ConnectionStage::Diverted;
        input.pending = false;
        performance.observe(input, 0.0);
        assert_eq!(performance.activation, 1.2);
    }

    #[test]
    fn consumption_cancels_the_treatment_and_its_receipt_even_on_a_large_frame() {
        let mut performance = Performance::default();
        let mut input = state(ConnectionStage::Detour);
        performance.observe(input, 0.0);
        input.claimed = true;
        input.protected = true;
        performance.observe(input, 0.0);
        assert_eq!(performance.treatment, TREATMENT);
        performance.observe(input, 0.8);
        assert!(Pose::sample(input, &performance, false).applicators > 0.0);
        input.protected = false;
        assert!(
            !performance
                .observe(input, 10.0)
                .contains(&CenterSound::Receipt)
        );
        assert_eq!(Pose::sample(input, &performance, false).applicators, 0.0);
        assert_eq!(performance.treatment, 0.0);
        assert!(performance.observe(input, 0.1).is_empty());
    }

    #[test]
    fn assessment_interrupts_at_its_current_alignment_then_every_branch_parks() {
        let mut input = state(ConnectionStage::Support);
        input.detour = true;
        let mut performance = Performance::default();
        performance.observe(input, 0.0);
        input.stage = ConnectionStage::Readiness;
        assert_eq!(performance.observe(input, 0.0), vec![CenterSound::Network]);
        assert_eq!(
            performance.observe(input, ASSEMBLY),
            vec![CenterSound::Latch]
        );
        input.inspections = 2;
        performance.observe(input, 0.0);
        performance.observe(input, 0.5);
        let before = Pose::sample(input, &performance, false);
        input.stage = ConnectionStage::Approach;
        assert!(performance.observe(input, 0.0).is_empty());
        let interrupted = Pose::sample(input, &performance, false);
        assert_eq!(interrupted.stamp, before.stamp);
        assert_eq!(performance.inspection, 0.0);
        assert_eq!(
            performance.observe(input, SHUTDOWN),
            vec![CenterSound::Vent; 3]
        );
        let parked = Pose::sample(input, &performance, false);
        assert_eq!(
            (
                parked.gate,
                parked.trainer_power,
                parked.support_power,
                parked.detour_power,
                parked.network
            ),
            (0.0, 0.0, 0.0, 0.0, 0.0)
        );
        for _ in 0..100 {
            assert!(performance.observe(input, 0.1).is_empty());
        }
    }

    #[test]
    fn recovery_and_fast_chair_completion_do_not_replay_or_delay_the_show() {
        for stage in [
            ConnectionStage::DetourReward,
            ConnectionStage::Readiness,
            ConnectionStage::Approach,
            ConnectionStage::Complete,
        ] {
            let mut input = state(stage);
            input.claimed = true;
            input.protected = true;
            input.inspections = 3;
            let mut performance = Performance::default();
            assert!(performance.observe(input, 100.0).is_empty());
            assert_eq!(
                (
                    performance.treatment,
                    performance.assembly,
                    performance.inspection,
                    performance.shutdown
                ),
                (0.0, 0.0, 0.0, 0.0)
            );
        }
        let mut input = state(ConnectionStage::Readiness);
        let mut performance = Performance::default();
        performance.observe(input, 0.0);
        input.stage = ConnectionStage::Approach;
        performance.observe(input, 0.0);
        input.stage = ConnectionStage::Complete;
        assert!(performance.observe(input, 0.01).is_empty());
        assert_eq!(performance.shutdown, 0.0);
    }

    #[test]
    fn pose_previews_are_finite_and_low_motion_preserves_terminal_states() {
        for argument in [
            "reception",
            "clearance",
            "ready",
            "warning",
            "pulse",
            "recovery",
            "direct",
            "detour",
            "treatment",
            "consumed",
            "assembly",
            "inspection1",
            "inspection2",
            "inspection3",
            "interrupted",
            "shutdown",
            "settled",
        ] {
            let beat = Showcase::parse(&format!("--center-beat={argument}")).unwrap();
            assert!(CombatLabEncounter::ALL.contains(&beat.fixture()));
            for elapsed in [0.0, 0.5, 2.8, 100.0] {
                let (input, performance) = beat.sample(elapsed);
                for reduced in [false, true] {
                    let pose = Pose::sample(input, &performance, reduced);
                    for value in [
                        pose.gate,
                        pose.stamp,
                        pose.receipt,
                        pose.applicators,
                        pose.network,
                        pose.trainer_power,
                        pose.detour_power,
                    ] {
                        assert!((0.0..=1.0).contains(&value), "{argument} {pose:?}");
                    }
                    if reduced {
                        assert_eq!(pose.applicators, 0.0);
                        assert_eq!(pose.stamp, 0.0);
                    }
                }
                if quiet(input.stage) && elapsed >= SHUTDOWN {
                    assert_eq!(Pose::sample(input, &performance, true).gate, 0.0);
                }
            }
        }
        assert!(Showcase::parse("--center-beat=unknown").is_none());
        let config = ShowcaseConfig {
            beat: Some(Showcase::Treatment),
            reduced: false,
            autoplay: false,
        };
        assert_eq!(config.active(&CombatLab::default()), None);
    }

    #[test]
    fn rigs_reuse_entities_across_stages_and_never_modify_gameplay() {
        let mut app = App::new();
        app.init_resource::<RunWorld>()
            .init_resource::<connection::ConnectionRuntime>()
            .init_resource::<Time>()
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<CombatLab>()
            .init_resource::<ShowcaseConfig>()
            .insert_resource(GameScreen::Gameplay)
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(Update, render_spectacle);
        let mut entities = app.world_mut().query_filtered::<Entity, With<Transform>>();
        let mut ids = Vec::new();
        for stage in connection::ConnectionStage::ALL {
            connection::prepare_preview(&mut app.world_mut().resource_mut::<RunWorld>(), stage);
            let before = app.world().resource::<RunWorld>().0.clone();
            app.update();
            app.update();
            let current = entities.iter(app.world()).collect::<Vec<_>>();
            assert!(current.len() < 400);
            if ids.is_empty() {
                ids = current;
            } else {
                assert_eq!(ids, current);
            }
            assert_eq!(app.world().resource::<RunWorld>().0, before);
        }
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
        app.update();
        assert_eq!(entities.iter(app.world()).count(), 0);
    }

    #[test]
    fn foreground_gate_parts_stay_inside_existing_solid_partition() {
        let solids = connection::layout(ConnectionStage::Readiness);
        for block in blocks()
            .into_iter()
            .filter(|block| matches!(block.kind, Part::GateStamp | Part::GateReceipt))
        {
            for offset in [Vec2::ZERO, Vec2::new(0.0, -16.0)] {
                assert!(solids.iter().any(|solid| {
                    let distance =
                        (block.position + offset - solid.center).abs() + block.size * 0.5;
                    distance.x <= solid.size.x * 0.5 && distance.y <= solid.size.y * 0.5
                }));
            }
        }
    }
}
