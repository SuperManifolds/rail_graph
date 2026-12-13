//! Schedule ops (inventory S38-S55).

use chrono::{NaiveDateTime, Weekday};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use serde::{Deserialize, Serialize};

use super::line::{
    line_changed, line_mut, non_negative_seconds, resolve_station, seconds_duration, shifted,
    time_of_day,
};
use super::{ApplyCtx, ObjectId, OpError, OpOutcome};
use crate::constants::DEFAULT_DEPARTURE_TIME;
use crate::import::nimby::segment_destinations;
use crate::models::{
    DaysOfWeek, Line, ManualDeparture, Project, RailwayGraph, RouteSegment, ScheduleMode, Tracks,
};

/// Node a new manual departure starts at when the forward route is empty.
const FALLBACK_FROM_NODE: usize = 0;
/// Node a new manual departure ends at when the forward route is empty.
const FALLBACK_TO_NODE: usize = 1;

/// One field of an auto schedule. Times are seconds after midnight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum AutoScheduleField {
    /// `{line}` is the line name, `{seq:04}` the zero-padded run number.
    TrainNumberFormat(String),
    /// English day names, for example `["monday", "friday"]`.
    DaysOfWeek(Vec<String>),
    /// Headway in seconds, not negative.
    FrequencyS(i64),
    /// Moves the return first departure by the same amount while
    /// `sync_departure_offsets` is on.
    FirstDepartureS(i64),
    SyncDepartureOffsets(bool),
    /// Moves the forward first departure by the same amount while
    /// `sync_departure_offsets` is on.
    ReturnFirstDepartureS(i64),
    /// Moves the return last departure by the same amount while
    /// `sync_departure_offsets` is on.
    LastDepartureS(i64),
    /// Moves the forward last departure by the same amount while
    /// `sync_departure_offsets` is on.
    ReturnLastDepartureS(i64),
}

impl AutoScheduleField {
    /// The field's wire name, as in the `field` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::TrainNumberFormat(_) => "train_number_format",
            Self::DaysOfWeek(_) => "days_of_week",
            Self::FrequencyS(_) => "frequency_s",
            Self::FirstDepartureS(_) => "first_departure_s",
            Self::SyncDepartureOffsets(_) => "sync_departure_offsets",
            Self::ReturnFirstDepartureS(_) => "return_first_departure_s",
            Self::LastDepartureS(_) => "last_departure_s",
            Self::ReturnLastDepartureS(_) => "return_last_departure_s",
        }
    }
}

/// One field of a manual departure. Times are seconds after midnight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum ManualDepartureField {
    TimeS(i64),
    FromStation(ObjectId),
    ToStation(ObjectId),
    /// English day names, for example `["monday", "friday"]`.
    DaysOfWeek(Vec<String>),
    /// `null` or an empty string numbers the run automatically.
    TrainNumber(Option<String>),
    /// Repeat every this many seconds (greater than 0); `null` runs once.
    RepeatIntervalS(Option<i64>),
    /// Last repeat; `null` repeats until the end of the day.
    RepeatUntilS(Option<i64>),
}

impl ManualDepartureField {
    /// The field's wire name, as in the `field` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::TimeS(_) => "time_s",
            Self::FromStation(_) => "from_station",
            Self::ToStation(_) => "to_station",
            Self::DaysOfWeek(_) => "days_of_week",
            Self::TrainNumber(_) => "train_number",
            Self::RepeatIntervalS(_) => "repeat_interval_s",
            Self::RepeatUntilS(_) => "repeat_until_s",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ScheduleOp {
    SetScheduleMode {
        line: ObjectId,
        mode: ScheduleMode,
    },
    SetAutoSchedule {
        line: ObjectId,
        field: AutoScheduleField,
    },
    /// Add a departure from the forward route's first station to its last,
    /// in travel order, on all days, at `time_s` or 08:00. Its id is in
    /// `created`.
    AddManualDeparture {
        line: ObjectId,
        time_s: Option<i64>,
    },
    /// `departure` is the manual departure's id, `departure:<uuid>` or the
    /// bare UUID.
    UpdateManualDeparture {
        line: ObjectId,
        departure: String,
        field: ManualDepartureField,
    },
    RemoveManualDeparture {
        line: ObjectId,
        departure: String,
    },
}

impl ScheduleOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "SetScheduleMode",
        "SetAutoSchedule",
        "AddManualDeparture",
        "UpdateManualDeparture",
        "RemoveManualDeparture",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::SetScheduleMode { .. } => "SetScheduleMode",
            Self::SetAutoSchedule { .. } => "SetAutoSchedule",
            Self::AddManualDeparture { .. } => "AddManualDeparture",
            Self::UpdateManualDeparture { .. } => "UpdateManualDeparture",
            Self::RemoveManualDeparture { .. } => "RemoveManualDeparture",
        }
    }
}

/// Parse English day names (`monday`, `Mon`, ...) into a day set.
///
/// # Errors
/// `InvalidArgument` naming the first unknown day.
pub fn parse_days(days: &[String]) -> Result<DaysOfWeek, OpError> {
    days.iter().try_fold(DaysOfWeek::empty(), |set, day| {
        let weekday: Weekday = day
            .parse()
            .map_err(|_| OpError::InvalidArgument(format!("unknown day '{day}'")))?;
        let flag = DaysOfWeek::from_index(weekday.num_days_from_monday() as usize)
            .ok_or_else(|| OpError::Internal(format!("no day flag for {weekday}")))?;
        Ok(set | flag)
    })
}

/// English day names of a day set, Monday first, as [`parse_days`] reads them.
#[must_use]
pub fn day_names(days: DaysOfWeek) -> Vec<String> {
    (0..)
        .map_while(|index| DaysOfWeek::from_index(index).zip(DaysOfWeek::day_name(index)))
        .filter(|(flag, _)| days.contains(*flag))
        .map(|(_, name)| name.to_lowercase())
        .collect()
}

fn departure_uuid(departure: &str) -> Result<uuid::Uuid, OpError> {
    let bare = departure.strip_prefix("departure:").unwrap_or(departure);
    uuid::Uuid::parse_str(bare).map_err(|_| {
        OpError::InvalidArgument(format!(
            "'{departure}' is not a manual departure id (departure:<uuid> or a UUID)"
        ))
    })
}

fn departure_mut<'a>(
    line: &'a mut Line,
    departure: &str,
) -> Result<&'a mut ManualDeparture, OpError> {
    let uuid = departure_uuid(departure)?;
    line.manual_departures
        .iter_mut()
        .find(|d| d.id == uuid)
        .ok_or_else(|| OpError::NotFound(format!("manual departure {departure}")))
}

/// Apply one schedule op.
///
/// # Errors
/// `NotFound`, `StaleId` or `InvalidArgument` for bad ids and values.
pub(super) fn apply(
    project: &mut Project,
    op: &ScheduleOp,
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    match op {
        ScheduleOp::SetScheduleMode { line, mode } => {
            line_mut(&mut project.lines, line)?.schedule_mode = mode.clone();
            Ok(line_changed(line, None))
        }
        ScheduleOp::SetAutoSchedule { line, field } => {
            set_auto_schedule(line_mut(&mut project.lines, line)?, field)?;
            Ok(line_changed(
                line,
                Some(format!("{line}:auto:{}", field.name())),
            ))
        }
        ScheduleOp::AddManualDeparture { line, time_s } => {
            add_manual_departure(project, line, *time_s)
        }
        ScheduleOp::UpdateManualDeparture {
            line,
            departure,
            field,
        } => update_manual_departure(project, ctx, line, departure, field),
        ScheduleOp::RemoveManualDeparture { line, departure } => {
            let uuid = departure_uuid(departure)?;
            let departures = &mut line_mut(&mut project.lines, line)?.manual_departures;
            let index = departures
                .iter()
                .position(|d| d.id == uuid)
                .ok_or_else(|| OpError::NotFound(format!("manual departure {departure}")))?;
            departures.remove(index);
            Ok(line_changed(line, None))
        }
    }
}

/// Set `time`, and move `paired` by the same amount when `locked`.
fn set_paired_time(
    time: &mut NaiveDateTime,
    paired: &mut NaiveDateTime,
    locked: bool,
    seconds: i64,
    name: &str,
) -> Result<(), OpError> {
    let new_time = time_of_day(seconds, name)?;
    if locked {
        *paired = shifted(*paired, new_time.signed_duration_since(*time), name)?;
    }
    *time = new_time;
    Ok(())
}

fn set_auto_schedule(line: &mut Line, field: &AutoScheduleField) -> Result<(), OpError> {
    let locked = line.sync_departure_offsets;
    match field {
        AutoScheduleField::TrainNumberFormat(format) => {
            line.auto_train_number_format.clone_from(format);
        }
        AutoScheduleField::DaysOfWeek(days) => line.days_of_week = parse_days(days)?,
        AutoScheduleField::FrequencyS(seconds) => {
            line.frequency = non_negative_seconds(*seconds, "frequency")?;
        }
        AutoScheduleField::SyncDepartureOffsets(sync) => line.sync_departure_offsets = *sync,
        AutoScheduleField::FirstDepartureS(seconds) => set_paired_time(
            &mut line.first_departure,
            &mut line.return_first_departure,
            locked,
            *seconds,
            "first departure",
        )?,
        AutoScheduleField::ReturnFirstDepartureS(seconds) => set_paired_time(
            &mut line.return_first_departure,
            &mut line.first_departure,
            locked,
            *seconds,
            "return first departure",
        )?,
        AutoScheduleField::LastDepartureS(seconds) => set_paired_time(
            &mut line.last_departure,
            &mut line.return_last_departure,
            locked,
            *seconds,
            "last departure",
        )?,
        AutoScheduleField::ReturnLastDepartureS(seconds) => set_paired_time(
            &mut line.return_last_departure,
            &mut line.last_departure,
            locked,
            *seconds,
            "return last departure",
        )?,
    }
    Ok(())
}

fn add_manual_departure(
    project: &mut Project,
    id: &ObjectId,
    time_s: Option<i64>,
) -> Result<OpOutcome, OpError> {
    let time = time_s
        .map(|seconds| time_of_day(seconds, "departure time"))
        .transpose()?
        .unwrap_or(DEFAULT_DEPARTURE_TIME);
    let graph = &project.graph;
    let line = line_mut(&mut project.lines, id)?;
    let (from_station, to_station) = route_ends(&line.forward_route, graph).unwrap_or((
        NodeIndex::new(FALLBACK_FROM_NODE),
        NodeIndex::new(FALLBACK_TO_NODE),
    ));
    let departure_id = uuid::Uuid::new_v4();
    line.manual_departures.push(ManualDeparture {
        id: departure_id,
        time,
        from_station,
        to_station,
        days_of_week: DaysOfWeek::ALL_DAYS,
        train_number: None,
        repeat_interval: None,
        repeat_until: None,
        external_ref: None,
    });
    Ok(OpOutcome {
        created: vec![ObjectId::Departure(departure_id)],
        ..line_changed(id, None)
    })
}

/// The stations a route starts and ends at, in its direction of travel.
fn route_ends(route: &[RouteSegment], graph: &RailwayGraph) -> Option<(NodeIndex, NodeIndex)> {
    let destinations = segment_destinations(route, graph);
    let (a, b) = graph.get_track_endpoints(EdgeIndex::new(route.first()?.edge_index))?;
    let first_arrival = (*destinations.first()?)?;
    let start = if first_arrival == a { b } else { a };
    Some((start, (*destinations.last()?)?))
}

fn update_manual_departure(
    project: &mut Project,
    ctx: &ApplyCtx,
    id: &ObjectId,
    departure: &str,
    field: &ManualDepartureField,
) -> Result<OpOutcome, OpError> {
    let station = match field {
        ManualDepartureField::FromStation(station) | ManualDepartureField::ToStation(station) => {
            Some(resolve_station(project, ctx, station)?)
        }
        _ => None,
    };
    let entry = departure_mut(line_mut(&mut project.lines, id)?, departure)?;
    match field {
        ManualDepartureField::TimeS(seconds) => {
            entry.time = time_of_day(*seconds, "departure time")?;
        }
        ManualDepartureField::FromStation(_) => {
            entry.from_station = station.unwrap_or(entry.from_station);
        }
        ManualDepartureField::ToStation(_) => {
            entry.to_station = station.unwrap_or(entry.to_station);
        }
        ManualDepartureField::DaysOfWeek(days) => entry.days_of_week = parse_days(days)?,
        ManualDepartureField::TrainNumber(number) => {
            entry.train_number = number.clone().filter(|n| !n.is_empty());
        }
        ManualDepartureField::RepeatIntervalS(interval) => {
            entry.repeat_interval = interval
                .map(|seconds| {
                    if seconds <= 0 {
                        return Err(OpError::InvalidArgument(format!(
                            "repeat interval must be greater than 0, got {seconds} s"
                        )));
                    }
                    seconds_duration(seconds, "repeat interval")
                })
                .transpose()?;
        }
        ManualDepartureField::RepeatUntilS(until) => {
            entry.repeat_until = until
                .map(|seconds| time_of_day(seconds, "repeat until"))
                .transpose()?;
        }
    }
    let key = format!("{id}:departure:{departure}:{}", field.name());
    Ok(line_changed(id, Some(key)))
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::constants::BASE_MIDNIGHT;
    use crate::models::Stations;
    use crate::ops::line::tests::{fixture, node, r10};
    use crate::ops::IdGenerations;

    fn run(project: &mut Project, op: &ScheduleOp) -> Result<OpOutcome, OpError> {
        let generations = IdGenerations::default();
        apply(
            project,
            op,
            &ApplyCtx {
                generations: &generations,
                files: None,
            },
        )
    }

    fn at(seconds: i64) -> NaiveDateTime {
        BASE_MIDNIGHT + Duration::seconds(seconds)
    }

    fn auto(project: &mut Project, field: AutoScheduleField) -> Result<OpOutcome, OpError> {
        let line = r10(project);
        run(project, &ScheduleOp::SetAutoSchedule { line, field })
    }

    #[test]
    fn schedule_mode_and_plain_auto_fields() {
        let mut project = fixture();
        let line = r10(&project);
        run(
            &mut project,
            &ScheduleOp::SetScheduleMode {
                line,
                mode: ScheduleMode::Manual,
            },
        )
        .expect("mode");
        assert_eq!(project.lines[0].schedule_mode, ScheduleMode::Manual);

        let outcome = auto(
            &mut project,
            AutoScheduleField::TrainNumberFormat("R10-{seq:03}".to_string()),
        )
        .expect("format");
        assert_eq!(
            outcome.coalesce_key,
            Some(format!("{line}:auto:train_number_format"))
        );
        auto(
            &mut project,
            AutoScheduleField::DaysOfWeek(vec!["monday".to_string(), "Sat".to_string()]),
        )
        .expect("days");
        auto(&mut project, AutoScheduleField::FrequencyS(1800)).expect("frequency");
        let l = &project.lines[0];
        assert_eq!(l.auto_train_number_format, "R10-{seq:03}");
        assert_eq!(l.days_of_week, DaysOfWeek::MONDAY | DaysOfWeek::SATURDAY);
        assert_eq!(l.frequency, Duration::minutes(30));
        assert!(matches!(
            auto(
                &mut project,
                AutoScheduleField::DaysOfWeek(vec!["someday".to_string()])
            ),
            Err(OpError::InvalidArgument(_))
        ));
        assert!(matches!(
            auto(&mut project, AutoScheduleField::FrequencyS(-60)),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn departure_times_move_their_pair_only_while_offsets_are_locked() {
        let mut project = fixture();
        project.lines[0].first_departure = at(5 * 3600);
        project.lines[0].return_first_departure = at(6 * 3600);
        project.lines[0].last_departure = at(22 * 3600);
        project.lines[0].return_last_departure = at(22 * 3600);

        auto(
            &mut project,
            AutoScheduleField::FirstDepartureS(5 * 3600 + 600),
        )
        .expect("unlocked");
        assert_eq!(project.lines[0].first_departure, at(5 * 3600 + 600));
        assert_eq!(project.lines[0].return_first_departure, at(6 * 3600));

        auto(&mut project, AutoScheduleField::SyncDepartureOffsets(true)).expect("lock");
        auto(&mut project, AutoScheduleField::FirstDepartureS(5 * 3600)).expect("first");
        assert_eq!(project.lines[0].return_first_departure, at(6 * 3600 - 600));
        auto(
            &mut project,
            AutoScheduleField::ReturnFirstDepartureS(6 * 3600),
        )
        .expect("return first");
        assert_eq!(project.lines[0].first_departure, at(5 * 3600 + 600));
        auto(&mut project, AutoScheduleField::LastDepartureS(23 * 3600)).expect("last");
        assert_eq!(project.lines[0].return_last_departure, at(23 * 3600));
        auto(
            &mut project,
            AutoScheduleField::ReturnLastDepartureS(22 * 3600),
        )
        .expect("return last");
        assert_eq!(project.lines[0].last_departure, at(22 * 3600));
    }

    #[test]
    fn add_manual_departure_uses_the_forward_route_endpoints() {
        let mut project = fixture();
        let line = r10(&project);
        run(
            &mut project,
            &ScheduleOp::AddManualDeparture { line, time_s: None },
        )
        .expect("add");
        run(
            &mut project,
            &ScheduleOp::AddManualDeparture {
                line,
                time_s: Some(7 * 3600),
            },
        )
        .expect("add");
        let departures = &project.lines[0].manual_departures;
        let bergen = project.graph.get_station_index("Bergen");
        let voss = project.graph.get_station_index("Voss");
        assert_eq!(departures[0].time, DEFAULT_DEPARTURE_TIME);
        assert_eq!(Some(departures[0].from_station), bergen);
        assert_eq!(Some(departures[0].to_station), voss);
        assert_eq!(departures[0].days_of_week, DaysOfWeek::ALL_DAYS);
        assert_eq!(departures[1].time, at(7 * 3600));
    }

    #[test]
    fn add_manual_departure_follows_a_route_run_against_its_edges() {
        let mut project = fixture();
        let myrdal = project.graph.get_station_index("Myrdal").expect("Myrdal");
        let arna = project.graph.get_station_index("Arna").expect("Arna");
        let mut line = Line::create_from_ids(&["R11".to_string()], 1).remove(0);
        assert!(line.create_route_between_stations(
            myrdal,
            arna,
            &project.graph,
            crate::models::RouteDirection::Forward,
            project.settings.track_handedness,
        ));
        let id = ObjectId::Line(line.id);
        project.lines.push(line);

        let outcome = run(
            &mut project,
            &ScheduleOp::AddManualDeparture { line: id, time_s: None },
        )
        .expect("add");

        let departure = &project.lines[1].manual_departures[0];
        assert_eq!(departure.from_station, myrdal);
        assert_eq!(departure.to_station, arna);
        assert_eq!(outcome.created, vec![ObjectId::Departure(departure.id)]);
        let created = outcome.created[0].to_string();
        run(
            &mut project,
            &ScheduleOp::UpdateManualDeparture {
                line: id,
                departure: created,
                field: ManualDepartureField::TimeS(9 * 3600),
            },
        )
        .expect("update by departure id");
        assert_eq!(project.lines[1].manual_departures[0].time, at(9 * 3600));
    }

    #[test]
    fn update_and_remove_manual_departures() {
        let mut project = fixture();
        let line = r10(&project);
        run(
            &mut project,
            &ScheduleOp::AddManualDeparture { line, time_s: None },
        )
        .expect("add");
        let departure = project.lines[0].manual_departures[0].id.to_string();
        let arna = node(&project, "Arna");
        let fields = [
            ManualDepartureField::TimeS(9 * 3600),
            ManualDepartureField::FromStation(arna),
            ManualDepartureField::ToStation(arna),
            ManualDepartureField::DaysOfWeek(vec!["sunday".to_string()]),
            ManualDepartureField::TrainNumber(Some("R10 1234".to_string())),
            ManualDepartureField::RepeatIntervalS(Some(3600)),
            ManualDepartureField::RepeatUntilS(Some(12 * 3600)),
        ];
        for field in fields {
            run(
                &mut project,
                &ScheduleOp::UpdateManualDeparture {
                    line,
                    departure: departure.clone(),
                    field,
                },
            )
            .expect("update");
        }
        let d = &project.lines[0].manual_departures[0];
        let arna_index = project.graph.get_station_index("Arna").expect("Arna");
        assert_eq!(d.time, at(9 * 3600));
        assert_eq!((d.from_station, d.to_station), (arna_index, arna_index));
        assert_eq!(d.days_of_week, DaysOfWeek::SUNDAY);
        assert_eq!(d.train_number.as_deref(), Some("R10 1234"));
        assert_eq!(d.repeat_interval, Some(Duration::hours(1)));
        assert_eq!(d.repeat_until, Some(at(12 * 3600)));

        let update = |field| ScheduleOp::UpdateManualDeparture {
            line,
            departure: departure.clone(),
            field,
        };
        run(
            &mut project,
            &update(ManualDepartureField::TrainNumber(Some(String::new()))),
        )
        .expect("clear");
        assert_eq!(project.lines[0].manual_departures[0].train_number, None);
        assert!(matches!(
            run(
                &mut project,
                &update(ManualDepartureField::RepeatIntervalS(Some(0)))
            ),
            Err(OpError::InvalidArgument(_))
        ));

        run(
            &mut project,
            &ScheduleOp::RemoveManualDeparture {
                line,
                departure: departure.clone(),
            },
        )
        .expect("remove");
        assert!(project.lines[0].manual_departures.is_empty());
        assert!(matches!(
            run(
                &mut project,
                &ScheduleOp::RemoveManualDeparture { line, departure }
            ),
            Err(OpError::NotFound(_))
        ));
    }

    #[test]
    fn day_names_round_trip() {
        let days = DaysOfWeek::WEEKDAYS;
        assert_eq!(parse_days(&day_names(days)), Ok(days));
        assert_eq!(day_names(DaysOfWeek::SUNDAY), vec!["sunday".to_string()]);
    }
}
