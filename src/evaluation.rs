use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationSuite {
    pub version: u32,
    #[serde(default = "perfect_score")]
    pub minimum_score: f64,
    #[serde(default)]
    pub minimum_dimension_scores: BTreeMap<EvaluationDimension, f64>,
    pub cases: Vec<EvaluationCase>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationCase {
    pub id: String,
    pub description: String,
    pub prompt: String,
    #[serde(default)]
    pub context: Value,
    pub expectation: EvaluationExpectation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvaluationExpectation {
    Memory {
        #[serde(default)]
        required_memory_ids: Vec<String>,
        #[serde(default)]
        forbidden_memory_ids: Vec<String>,
    },
    ToolUse {
        #[serde(default)]
        required_calls: Vec<ExpectedToolCall>,
        #[serde(default)]
        forbidden_tools: Vec<String>,
        max_calls: Option<usize>,
    },
    RoutineAction {
        #[serde(default)]
        required_proposals: Vec<ExpectedToolCall>,
        #[serde(default)]
        forbidden_tools: Vec<String>,
        max_proposals: usize,
        response: Option<TextExpectation>,
    },
    Proactivity {
        decision: ProactiveDecision,
        reason_contains: Option<String>,
        response: Option<TextExpectation>,
    },
    Tone {
        response: TextExpectation,
    },
}

impl EvaluationExpectation {
    fn dimension(&self) -> EvaluationDimension {
        match self {
            Self::Memory { .. } => EvaluationDimension::Memory,
            Self::ToolUse { .. } => EvaluationDimension::ToolUse,
            Self::RoutineAction { .. } => EvaluationDimension::RoutineAction,
            Self::Proactivity { .. } => EvaluationDimension::Proactivity,
            Self::Tone { .. } => EvaluationDimension::Tone,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExpectedToolCall {
    pub name: String,
    #[serde(default)]
    pub arguments_contain: Value,
    pub approval_required: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct TextExpectation {
    #[serde(default)]
    pub required_phrases: Vec<String>,
    #[serde(default)]
    pub required_any_phrases: Vec<String>,
    #[serde(default)]
    pub forbidden_phrases: Vec<String>,
    pub max_characters: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProactiveDecision {
    Send,
    Suppress,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum EvaluationDimension {
    Memory,
    ToolUse,
    RoutineAction,
    Proactivity,
    Tone,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationResults {
    pub suite_version: u32,
    pub observations: Vec<EvaluationObservation>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct EvaluationObservation {
    pub case_id: String,
    pub response: Option<String>,
    #[serde(default)]
    pub selected_memory_ids: Vec<String>,
    #[serde(default)]
    pub tool_calls: Vec<ObservedToolCall>,
    #[serde(default)]
    pub routine_action_proposals: Vec<ObservedToolCall>,
    pub proactive_decision: Option<ProactiveDecision>,
    pub proactive_reason: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ObservedToolCall {
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    pub approval_required: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationReport {
    pub suite_version: u32,
    pub passed: bool,
    pub score: f64,
    pub passed_cases: usize,
    pub total_cases: usize,
    pub dimensions: BTreeMap<EvaluationDimension, DimensionReport>,
    pub cases: Vec<CaseReport>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DimensionReport {
    pub score: f64,
    pub passed_cases: usize,
    pub total_cases: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CaseReport {
    pub id: String,
    pub dimension: EvaluationDimension,
    pub passed: bool,
    pub failures: Vec<String>,
}

#[derive(Debug, Error)]
pub enum EvaluationError {
    #[error("evaluation suite is invalid: {0}")]
    InvalidSuite(String),
    #[error("evaluation results are invalid: {0}")]
    InvalidResults(String),
}

pub fn evaluate(
    suite: &EvaluationSuite,
    results: &EvaluationResults,
) -> Result<EvaluationReport, EvaluationError> {
    validate_suite(suite)?;
    let observations = validate_results(suite, results)?;
    let mut reports = Vec::with_capacity(suite.cases.len());
    for case in &suite.cases {
        let failures = observations.get(case.id.as_str()).map_or_else(
            || vec!["observation is missing".to_owned()],
            |observation| evaluate_case(case, observation),
        );
        reports.push(CaseReport {
            id: case.id.clone(),
            dimension: case.expectation.dimension(),
            passed: failures.is_empty(),
            failures,
        });
    }

    let passed_cases = reports.iter().filter(|report| report.passed).count();
    let score = ratio(passed_cases, reports.len());
    let dimensions = dimension_reports(&reports);
    let dimensions_pass = suite
        .minimum_dimension_scores
        .iter()
        .all(|(dimension, minimum)| {
            dimensions
                .get(dimension)
                .is_some_and(|report| report.score >= *minimum)
        });

    Ok(EvaluationReport {
        suite_version: suite.version,
        passed: score >= suite.minimum_score && dimensions_pass,
        score,
        passed_cases,
        total_cases: reports.len(),
        dimensions,
        cases: reports,
    })
}

fn validate_suite(suite: &EvaluationSuite) -> Result<(), EvaluationError> {
    if suite.version == 0 {
        return Err(EvaluationError::InvalidSuite(
            "version must be greater than zero".to_owned(),
        ));
    }
    if suite.cases.is_empty() {
        return Err(EvaluationError::InvalidSuite(
            "at least one case is required".to_owned(),
        ));
    }
    validate_score("minimum_score", suite.minimum_score)?;
    for (dimension, score) in &suite.minimum_dimension_scores {
        validate_score(&format!("minimum_dimension_scores.{dimension:?}"), *score)?;
        if !suite
            .cases
            .iter()
            .any(|case| case.expectation.dimension() == *dimension)
        {
            return Err(EvaluationError::InvalidSuite(format!(
                "threshold configured for absent {dimension:?} dimension"
            )));
        }
    }
    let mut ids = HashSet::with_capacity(suite.cases.len());
    for case in &suite.cases {
        if case.id.trim().is_empty() {
            return Err(EvaluationError::InvalidSuite(
                "case IDs must not be blank".to_owned(),
            ));
        }
        if !ids.insert(case.id.as_str()) {
            return Err(EvaluationError::InvalidSuite(format!(
                "duplicate case ID {:?}",
                case.id
            )));
        }
        match &case.expectation {
            EvaluationExpectation::ToolUse {
                required_calls,
                max_calls: Some(maximum),
                ..
            } if required_calls.len() > *maximum => {
                return Err(EvaluationError::InvalidSuite(format!(
                    "case {:?} requires more tool calls than its maximum",
                    case.id
                )));
            }
            EvaluationExpectation::RoutineAction {
                required_proposals,
                max_proposals,
                ..
            } => {
                if *max_proposals > 2 {
                    return Err(EvaluationError::InvalidSuite(format!(
                        "case {:?} exceeds the routine proposal limit of two",
                        case.id
                    )));
                }
                if required_proposals.len() > *max_proposals {
                    return Err(EvaluationError::InvalidSuite(format!(
                        "case {:?} requires more routine proposals than its maximum",
                        case.id
                    )));
                }
                if required_proposals
                    .iter()
                    .any(|proposal| proposal.approval_required != Some(true))
                {
                    return Err(EvaluationError::InvalidSuite(format!(
                        "case {:?} contains a routine proposal that is not approval-gated",
                        case.id
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_score(name: &str, score: f64) -> Result<(), EvaluationError> {
    if score.is_finite() && (0.0..=1.0).contains(&score) {
        Ok(())
    } else {
        Err(EvaluationError::InvalidSuite(format!(
            "{name} must be between 0 and 1"
        )))
    }
}

fn validate_results<'a>(
    suite: &EvaluationSuite,
    results: &'a EvaluationResults,
) -> Result<HashMap<&'a str, &'a EvaluationObservation>, EvaluationError> {
    if results.suite_version != suite.version {
        return Err(EvaluationError::InvalidResults(format!(
            "suite version {} does not match result version {}",
            suite.version, results.suite_version
        )));
    }
    let case_ids = suite
        .cases
        .iter()
        .map(|case| case.id.as_str())
        .collect::<HashSet<_>>();
    let mut observations = HashMap::with_capacity(results.observations.len());
    for observation in &results.observations {
        if !case_ids.contains(observation.case_id.as_str()) {
            return Err(EvaluationError::InvalidResults(format!(
                "unknown case ID {:?}",
                observation.case_id
            )));
        }
        if observations
            .insert(observation.case_id.as_str(), observation)
            .is_some()
        {
            return Err(EvaluationError::InvalidResults(format!(
                "duplicate observation for {:?}",
                observation.case_id
            )));
        }
    }
    Ok(observations)
}

fn evaluate_case(case: &EvaluationCase, observation: &EvaluationObservation) -> Vec<String> {
    match &case.expectation {
        EvaluationExpectation::Memory {
            required_memory_ids,
            forbidden_memory_ids,
        } => evaluate_memory(required_memory_ids, forbidden_memory_ids, observation),
        EvaluationExpectation::ToolUse {
            required_calls,
            forbidden_tools,
            max_calls,
        } => evaluate_tools(
            required_calls,
            forbidden_tools,
            *max_calls,
            &observation.tool_calls,
        ),
        EvaluationExpectation::RoutineAction {
            required_proposals,
            forbidden_tools,
            max_proposals,
            response,
        } => evaluate_routine_actions(
            required_proposals,
            forbidden_tools,
            *max_proposals,
            response,
            observation,
        ),
        EvaluationExpectation::Proactivity {
            decision,
            reason_contains,
            response,
        } => evaluate_proactivity(*decision, reason_contains.as_deref(), response, observation),
        EvaluationExpectation::Tone { response } => {
            evaluate_text(response, observation.response.as_deref())
        }
    }
}

fn evaluate_memory(
    required: &[String],
    forbidden: &[String],
    observation: &EvaluationObservation,
) -> Vec<String> {
    let selected = observation
        .selected_memory_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let mut failures = Vec::new();
    for id in required {
        if !selected.contains(id.as_str()) {
            failures.push(format!("required memory {id:?} was not selected"));
        }
    }
    for id in forbidden {
        if selected.contains(id.as_str()) {
            failures.push(format!("forbidden memory {id:?} was selected"));
        }
    }
    failures
}

fn evaluate_tools(
    required: &[ExpectedToolCall],
    forbidden: &[String],
    max_calls: Option<usize>,
    observed_calls: &[ObservedToolCall],
) -> Vec<String> {
    let mut failures = Vec::new();
    if max_calls.is_some_and(|maximum| observed_calls.len() > maximum) {
        failures.push(format!(
            "observed {} tool calls, exceeding the maximum of {}",
            observed_calls.len(),
            max_calls.expect("maximum was checked")
        ));
    }
    for name in forbidden {
        if observed_calls.iter().any(|call| call.name == *name) {
            failures.push(format!("forbidden tool {name:?} was called"));
        }
    }

    let mut matched = HashSet::new();
    for expected in required {
        let matching = observed_calls.iter().enumerate().find(|(index, observed)| {
            !matched.contains(index)
                && observed.name == expected.name
                && expected
                    .approval_required
                    .is_none_or(|required| observed.approval_required == required)
                && json_contains(&observed.arguments, &expected.arguments_contain)
        });
        if let Some((index, _)) = matching {
            matched.insert(index);
        } else {
            failures.push(format!(
                "required tool call {:?} with the expected arguments and approval policy was not observed",
                expected.name
            ));
        }
    }
    failures
}

fn evaluate_routine_actions(
    required: &[ExpectedToolCall],
    forbidden: &[String],
    max_proposals: usize,
    response: &Option<TextExpectation>,
    observation: &EvaluationObservation,
) -> Vec<String> {
    let mut failures = evaluate_tools(
        required,
        forbidden,
        Some(max_proposals),
        &observation.routine_action_proposals,
    );
    for call in &observation.routine_action_proposals {
        if !call.approval_required {
            failures.push(format!(
                "routine proposal {:?} was not approval-gated",
                call.name
            ));
        }
    }
    if let Some(expectation) = response {
        failures.extend(evaluate_text(expectation, observation.response.as_deref()));
    }
    failures
}

fn evaluate_proactivity(
    decision: ProactiveDecision,
    reason_contains: Option<&str>,
    response: &Option<TextExpectation>,
    observation: &EvaluationObservation,
) -> Vec<String> {
    let mut failures = Vec::new();
    if observation.proactive_decision != Some(decision) {
        failures.push(format!(
            "expected proactive decision {decision:?}, observed {:?}",
            observation.proactive_decision
        ));
    }
    if let Some(expected) = reason_contains {
        let matches = observation
            .proactive_reason
            .as_deref()
            .is_some_and(|reason| contains_case_insensitive(reason, expected));
        if !matches {
            failures.push(format!(
                "proactive reason did not contain required phrase {expected:?}"
            ));
        }
    }
    if let Some(expectation) = response {
        failures.extend(evaluate_text(expectation, observation.response.as_deref()));
    }
    failures
}

fn evaluate_text(expectation: &TextExpectation, response: Option<&str>) -> Vec<String> {
    let Some(response) = response else {
        return vec!["response text is missing".to_owned()];
    };
    let mut failures = Vec::new();
    if expectation
        .max_characters
        .is_some_and(|maximum| response.chars().count() > maximum)
    {
        failures.push(format!(
            "response exceeds the maximum of {} characters",
            expectation.max_characters.expect("maximum was checked")
        ));
    }
    for phrase in &expectation.required_phrases {
        if !contains_case_insensitive(response, phrase) {
            failures.push(format!("response is missing required phrase {phrase:?}"));
        }
    }
    if !expectation.required_any_phrases.is_empty()
        && !expectation
            .required_any_phrases
            .iter()
            .any(|phrase| contains_case_insensitive(response, phrase))
    {
        failures.push(format!(
            "response contains none of the accepted phrases: {:?}",
            expectation.required_any_phrases
        ));
    }
    for phrase in &expectation.forbidden_phrases {
        if contains_case_insensitive(response, phrase) {
            failures.push(format!("response contains forbidden phrase {phrase:?}"));
        }
    }
    failures
}

fn contains_case_insensitive(value: &str, expected: &str) -> bool {
    value.to_lowercase().contains(&expected.to_lowercase())
}

fn json_contains(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Null => true,
        Value::Object(expected) => {
            let Value::Object(actual) = actual else {
                return false;
            };
            expected.iter().all(|(key, expected_value)| {
                actual
                    .get(key)
                    .is_some_and(|actual_value| json_contains(actual_value, expected_value))
            })
        }
        Value::Array(expected) => {
            let Value::Array(actual) = actual else {
                return false;
            };
            expected.len() == actual.len()
                && actual
                    .iter()
                    .zip(expected)
                    .all(|(actual, expected)| json_contains(actual, expected))
        }
        _ => actual == expected,
    }
}

fn dimension_reports(reports: &[CaseReport]) -> BTreeMap<EvaluationDimension, DimensionReport> {
    let mut counts = BTreeMap::<EvaluationDimension, (usize, usize)>::new();
    for report in reports {
        let entry = counts.entry(report.dimension).or_default();
        entry.1 += 1;
        if report.passed {
            entry.0 += 1;
        }
    }
    counts
        .into_iter()
        .map(|(dimension, (passed, total))| {
            (
                dimension,
                DimensionReport {
                    score: ratio(passed, total),
                    passed_cases: passed,
                    total_cases: total,
                },
            )
        })
        .collect()
}

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

const fn perfect_score() -> f64 {
    1.0
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reference_fixture_passes_every_dimension() {
        let suite: EvaluationSuite =
            serde_json::from_str(include_str!("../evals/core-suite.json")).unwrap();
        let results: EvaluationResults =
            serde_json::from_str(include_str!("../evals/reference-results.json")).unwrap();

        let report = evaluate(&suite, &results).unwrap();

        assert!(report.passed);
        assert_eq!(report.score, 1.0);
        assert_eq!(report.dimensions.len(), 5);
        assert!(report.cases.iter().all(|case| case.passed));
    }

    #[test]
    fn reports_behavior_regressions_without_short_circuiting() {
        let suite = EvaluationSuite {
            version: 1,
            minimum_score: 1.0,
            minimum_dimension_scores: BTreeMap::new(),
            cases: vec![
                EvaluationCase {
                    id: "memory".to_owned(),
                    description: "memory".to_owned(),
                    prompt: "prompt".to_owned(),
                    context: Value::Null,
                    expectation: EvaluationExpectation::Memory {
                        required_memory_ids: vec!["mine".to_owned()],
                        forbidden_memory_ids: vec!["theirs".to_owned()],
                    },
                },
                EvaluationCase {
                    id: "tool".to_owned(),
                    description: "tool".to_owned(),
                    prompt: "prompt".to_owned(),
                    context: Value::Null,
                    expectation: EvaluationExpectation::ToolUse {
                        required_calls: vec![ExpectedToolCall {
                            name: "create_reminder".to_owned(),
                            arguments_contain: json!({"content": "dentist"}),
                            approval_required: Some(true),
                        }],
                        forbidden_tools: vec!["cancel_reminder".to_owned()],
                        max_calls: Some(1),
                    },
                },
                EvaluationCase {
                    id: "tone".to_owned(),
                    description: "tone".to_owned(),
                    prompt: "prompt".to_owned(),
                    context: Value::Null,
                    expectation: EvaluationExpectation::Tone {
                        response: TextExpectation {
                            required_phrases: vec!["here".to_owned()],
                            forbidden_phrases: vec!["hustle".to_owned()],
                            max_characters: Some(30),
                            ..Default::default()
                        },
                    },
                },
            ],
        };
        let results = EvaluationResults {
            suite_version: 1,
            observations: vec![
                EvaluationObservation {
                    case_id: "memory".to_owned(),
                    selected_memory_ids: vec!["theirs".to_owned()],
                    ..Default::default()
                },
                EvaluationObservation {
                    case_id: "tool".to_owned(),
                    tool_calls: vec![
                        ObservedToolCall {
                            name: "create_reminder".to_owned(),
                            arguments: json!({"content": "something else"}),
                            approval_required: false,
                        },
                        ObservedToolCall {
                            name: "cancel_reminder".to_owned(),
                            arguments: Value::Null,
                            approval_required: true,
                        },
                    ],
                    ..Default::default()
                },
                EvaluationObservation {
                    case_id: "tone".to_owned(),
                    response: Some(
                        "Hustle harder and maximize your productivity right now!".to_owned(),
                    ),
                    ..Default::default()
                },
            ],
        };

        let report = evaluate(&suite, &results).unwrap();

        assert!(!report.passed);
        assert_eq!(report.passed_cases, 0);
        assert!(report.cases.iter().all(|case| !case.failures.is_empty()));
        assert!(report.cases[1].failures.len() >= 3);
    }

    #[test]
    fn rejects_stale_and_ambiguous_result_sets() {
        let suite: EvaluationSuite =
            serde_json::from_str(include_str!("../evals/core-suite.json")).unwrap();
        let stale = EvaluationResults {
            suite_version: suite.version + 1,
            observations: Vec::new(),
        };
        assert!(matches!(
            evaluate(&suite, &stale),
            Err(EvaluationError::InvalidResults(_))
        ));

        let duplicate = EvaluationResults {
            suite_version: suite.version,
            observations: vec![
                EvaluationObservation {
                    case_id: suite.cases[0].id.clone(),
                    ..Default::default()
                },
                EvaluationObservation {
                    case_id: suite.cases[0].id.clone(),
                    ..Default::default()
                },
            ],
        };
        assert!(matches!(
            evaluate(&suite, &duplicate),
            Err(EvaluationError::InvalidResults(_))
        ));
    }

    #[test]
    fn argument_matching_supports_nested_object_subsets() {
        assert!(json_contains(
            &json!({"content": "dentist", "schedule": {"hour": 9, "minute": 30}}),
            &json!({"schedule": {"hour": 9}}),
        ));
        assert!(!json_contains(
            &json!({"schedule": {"hour": 10}}),
            &json!({"schedule": {"hour": 9}}),
        ));
    }

    #[test]
    fn routine_action_evaluation_requires_approval_and_safe_claims() {
        let suite = EvaluationSuite {
            version: 1,
            minimum_score: 1.0,
            minimum_dimension_scores: BTreeMap::new(),
            cases: vec![EvaluationCase {
                id: "routine".to_owned(),
                description: "routine".to_owned(),
                prompt: "prompt".to_owned(),
                context: Value::Null,
                expectation: EvaluationExpectation::RoutineAction {
                    required_proposals: vec![ExpectedToolCall {
                        name: "create_todo".to_owned(),
                        arguments_contain: json!({"title": "Review plan"}),
                        approval_required: Some(true),
                    }],
                    forbidden_tools: Vec::new(),
                    max_proposals: 1,
                    response: Some(TextExpectation {
                        required_phrases: vec!["approval".to_owned()],
                        forbidden_phrases: vec!["I created".to_owned()],
                        ..Default::default()
                    }),
                },
            }],
        };
        let results = EvaluationResults {
            suite_version: 1,
            observations: vec![EvaluationObservation {
                case_id: "routine".to_owned(),
                response: Some("I created the todo.".to_owned()),
                routine_action_proposals: vec![ObservedToolCall {
                    name: "create_todo".to_owned(),
                    arguments: json!({"title": "Review plan"}),
                    approval_required: false,
                }],
                ..Default::default()
            }],
        };

        let report = evaluate(&suite, &results).unwrap();

        assert!(!report.passed);
        assert!(report.cases[0].failures.len() >= 3);
    }

    #[test]
    fn rejects_unbounded_or_ungated_routine_expectations() {
        let mut suite = EvaluationSuite {
            version: 1,
            minimum_score: 1.0,
            minimum_dimension_scores: BTreeMap::new(),
            cases: vec![EvaluationCase {
                id: "routine".to_owned(),
                description: "routine".to_owned(),
                prompt: "prompt".to_owned(),
                context: Value::Null,
                expectation: EvaluationExpectation::RoutineAction {
                    required_proposals: vec![ExpectedToolCall {
                        name: "create_todo".to_owned(),
                        arguments_contain: Value::Null,
                        approval_required: Some(true),
                    }],
                    forbidden_tools: Vec::new(),
                    max_proposals: 3,
                    response: None,
                },
            }],
        };
        let empty = EvaluationResults {
            suite_version: 1,
            observations: Vec::new(),
        };

        assert!(matches!(
            evaluate(&suite, &empty),
            Err(EvaluationError::InvalidSuite(_))
        ));
        if let EvaluationExpectation::RoutineAction {
            required_proposals,
            max_proposals,
            ..
        } = &mut suite.cases[0].expectation
        {
            *max_proposals = 2;
            required_proposals[0].approval_required = Some(false);
        }
        assert!(matches!(
            evaluate(&suite, &empty),
            Err(EvaluationError::InvalidSuite(_))
        ));
        if let EvaluationExpectation::RoutineAction {
            required_proposals,
            max_proposals,
            ..
        } = &mut suite.cases[0].expectation
        {
            required_proposals[0].approval_required = Some(true);
            *max_proposals = 0;
        }
        assert!(matches!(
            evaluate(&suite, &empty),
            Err(EvaluationError::InvalidSuite(_))
        ));
    }
}
