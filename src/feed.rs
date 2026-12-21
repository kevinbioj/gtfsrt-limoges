//! Realtime store and its GTFS-RT encodings.
//!
//! The entities serialize to the JSON output as is; `proto` holds the subset of the GTFS-RT messages they convert to.

use std::sync::Mutex;

use indexmap::IndexMap;
use serde::Serialize;

use crate::siri::{JourneyFrame, VehicleJourney};

/// Age, in seconds, after which a trip update that is no longer refreshed gets dropped.
const MAX_AGE: i64 = 10 * 60;
/// Seconds a trip update is kept after its last arrival, whatever its age.
const LAST_ARRIVAL_MARGIN: i64 = 2 * 60;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TripDescriptor {
    trip_id: String,
    schedule_relationship: ScheduleRelationship,
    route_id: String,
    direction_id: u32,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ScheduleRelationship {
    Scheduled = 0,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TripUpdate {
    trip: TripDescriptor,
    stop_time_update: Vec<StopTimeUpdate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vehicle: Option<VehicleDescriptor>,
    #[serde(serialize_with = "as_string")]
    timestamp: i64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StopTimeUpdate {
    stop_sequence: u32,
    arrival: StopTimeEvent,
    departure: StopTimeEvent,
    stop_id: String,
    schedule_relationship: ScheduleRelationship,
}

#[derive(Clone, Copy, Serialize)]
struct StopTimeEvent {
    #[serde(serialize_with = "as_string")]
    time: i64,
}

#[derive(Clone, Serialize)]
struct VehicleDescriptor {
    id: String,
    label: String,
}

/// 64-bit integers are strings in the protobuf JSON mapping.
fn as_string<S: serde::Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

impl TripUpdate {
    /// Returns nothing when the journey has no estimated arrival.
    fn new(journey: VehicleJourney, timestamp: i64) -> Option<Self> {
        let stop_time_update: Vec<_> = journey
            .estimated_calls
            .estimated_call
            .into_iter()
            .filter_map(|call| {
                // Only arrivals are provided: vehicles are deemed to leave at once
                let event = StopTimeEvent { time: call.expected_arrival_time?.as_second() };
                Some(StopTimeUpdate {
                    stop_sequence: call.order,
                    arrival: event,
                    departure: event,
                    stop_id: call.stop_point_ref,
                    schedule_relationship: ScheduleRelationship::Scheduled,
                })
            })
            .collect();
        if stop_time_update.is_empty() {
            return None;
        }

        Some(Self {
            trip: TripDescriptor {
                trip_id: journey.framed_vehicle_journey_ref.data_frame_ref,
                schedule_relationship: ScheduleRelationship::Scheduled,
                route_id: journey.line_ref.replacen(":LOC", "", 1),
                direction_id: if journey.direction_name.as_deref() == Some("A") { 0 } else { 1 },
            },
            stop_time_update,
            vehicle: journey
                .vehicle_ref
                .filter(|id| !id.is_empty())
                .map(|id| VehicleDescriptor { label: id.clone(), id }),
            timestamp,
        })
    }
}

// --- Feed

#[derive(Serialize)]
pub struct Feed {
    header: Header,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    entity: Vec<Entity>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    gtfs_realtime_version: &'static str,
    incrementality: Incrementality,
    #[serde(serialize_with = "as_string")]
    timestamp: i64,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Incrementality {
    FullDataset = 0,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entity {
    id: String,
    trip_update: TripUpdate,
}

impl Feed {
    pub fn empty(now: i64) -> Self {
        let header =
            Header { gtfs_realtime_version: "2.0", incrementality: Incrementality::FullDataset, timestamp: now };
        Self { header, entity: Vec::new() }
    }
}

// --- Store

#[derive(Default)]
pub struct Store {
    /// By entity id.
    trip_updates: Mutex<IndexMap<String, TripUpdate>>,
}

impl Store {
    /// Inserts or replaces the trip updates of the given frames; returns how many there were.
    pub fn update(&self, frames: Vec<JourneyFrame>) -> usize {
        let mut trip_updates = self.trip_updates.lock().unwrap();
        let mut count = 0;
        for frame in frames {
            let recorded_at = frame.recorded_at_time.as_second();
            for journey in frame.estimated_vehicle_journey {
                let Some(update) = TripUpdate::new(journey, recorded_at) else { continue };
                trip_updates.insert(format!("ET:{}", update.trip.trip_id), update);
                count += 1;
            }
        }
        count
    }

    pub fn feed(&self, now: i64) -> Feed {
        let trip_updates = self.trip_updates.lock().unwrap();
        let entity =
            trip_updates.iter().map(|(id, update)| Entity { id: id.clone(), trip_update: update.clone() }).collect();
        Feed { entity, ..Feed::empty(now) }
    }

    /// Drops the trip updates that are no longer refreshed.
    pub fn sweep(&self, now: i64) {
        self.trip_updates.lock().unwrap().retain(|_, update| {
            let last_stop = update.stop_time_update.last();
            last_stop.is_some_and(|stop| now <= stop.arrival.time + LAST_ARRIVAL_MARGIN)
                || now - update.timestamp < MAX_AGE
        });
    }
}

// --- Protobuf

impl Feed {
    pub fn to_protobuf(&self) -> Vec<u8> {
        let message = proto::FeedMessage {
            header: Some(proto::FeedHeader {
                gtfs_realtime_version: Some(self.header.gtfs_realtime_version.to_owned()),
                incrementality: Some(self.header.incrementality as i32),
                timestamp: Some(self.header.timestamp as u64),
            }),
            entity: self
                .entity
                .iter()
                .map(|entity| proto::FeedEntity {
                    id: Some(entity.id.clone()),
                    trip_update: Some((&entity.trip_update).into()),
                })
                .collect(),
        };
        prost::Message::encode_to_vec(&message)
    }
}

impl From<&TripUpdate> for proto::TripUpdate {
    fn from(update: &TripUpdate) -> Self {
        let event = |event: StopTimeEvent| Some(proto::StopTimeEvent { time: Some(event.time) });
        Self {
            trip: Some(proto::TripDescriptor {
                trip_id: Some(update.trip.trip_id.clone()),
                schedule_relationship: Some(update.trip.schedule_relationship as i32),
                route_id: Some(update.trip.route_id.clone()),
                direction_id: Some(update.trip.direction_id),
            }),
            stop_time_update: update
                .stop_time_update
                .iter()
                .map(|stop| proto::StopTimeUpdate {
                    stop_sequence: Some(stop.stop_sequence),
                    arrival: event(stop.arrival),
                    departure: event(stop.departure),
                    stop_id: Some(stop.stop_id.clone()),
                    schedule_relationship: Some(stop.schedule_relationship as i32),
                })
                .collect(),
            vehicle: update.vehicle.as_ref().map(|vehicle| proto::VehicleDescriptor {
                id: Some(vehicle.id.clone()),
                label: Some(vehicle.label.clone()),
            }),
            timestamp: Some(update.timestamp as u64),
        }
    }
}

/// Subset of <https://gtfs.org/documentation/realtime/proto/>. Every scalar is optional so that explicitly set default
/// values get encoded, as proto2 does.
mod proto {
    #[derive(prost::Message)]
    pub struct FeedMessage {
        #[prost(message, optional, tag = "1")]
        pub header: Option<FeedHeader>,
        #[prost(message, repeated, tag = "2")]
        pub entity: Vec<FeedEntity>,
    }

    #[derive(prost::Message)]
    pub struct FeedHeader {
        #[prost(string, optional, tag = "1")]
        pub gtfs_realtime_version: Option<String>,
        #[prost(int32, optional, tag = "2")]
        pub incrementality: Option<i32>,
        #[prost(uint64, optional, tag = "3")]
        pub timestamp: Option<u64>,
    }

    #[derive(prost::Message)]
    pub struct FeedEntity {
        #[prost(string, optional, tag = "1")]
        pub id: Option<String>,
        #[prost(message, optional, tag = "3")]
        pub trip_update: Option<TripUpdate>,
    }

    #[derive(prost::Message)]
    pub struct TripUpdate {
        #[prost(message, optional, tag = "1")]
        pub trip: Option<TripDescriptor>,
        #[prost(message, repeated, tag = "2")]
        pub stop_time_update: Vec<StopTimeUpdate>,
        #[prost(message, optional, tag = "3")]
        pub vehicle: Option<VehicleDescriptor>,
        #[prost(uint64, optional, tag = "4")]
        pub timestamp: Option<u64>,
    }

    #[derive(prost::Message)]
    pub struct StopTimeUpdate {
        #[prost(uint32, optional, tag = "1")]
        pub stop_sequence: Option<u32>,
        #[prost(message, optional, tag = "2")]
        pub arrival: Option<StopTimeEvent>,
        #[prost(message, optional, tag = "3")]
        pub departure: Option<StopTimeEvent>,
        #[prost(string, optional, tag = "4")]
        pub stop_id: Option<String>,
        #[prost(int32, optional, tag = "5")]
        pub schedule_relationship: Option<i32>,
    }

    #[derive(prost::Message)]
    pub struct StopTimeEvent {
        #[prost(int64, optional, tag = "2")]
        pub time: Option<i64>,
    }

    #[derive(prost::Message)]
    pub struct TripDescriptor {
        #[prost(string, optional, tag = "1")]
        pub trip_id: Option<String>,
        #[prost(int32, optional, tag = "4")]
        pub schedule_relationship: Option<i32>,
        #[prost(string, optional, tag = "5")]
        pub route_id: Option<String>,
        #[prost(uint32, optional, tag = "6")]
        pub direction_id: Option<u32>,
    }

    #[derive(prost::Message)]
    pub struct VehicleDescriptor {
        #[prost(string, optional, tag = "1")]
        pub id: Option<String>,
        #[prost(string, optional, tag = "2")]
        pub label: Option<String>,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::siri::tests::frames;

    const RECORDED_AT: i64 = 1_797_890_400; // 2026-12-21T23:00:00+01:00

    /// Holds the updates of a single journey, given the XML of its vehicle and calls.
    fn store(journey: &str) -> Store {
        let store = Store::default();
        store.update(frames(&format!(
            "<EstimatedJourneyVersionFrame>
                <RecordedAtTime>2026-12-21T23:00:00.546544588+01:00</RecordedAtTime>
                <EstimatedVehicleJourney>
                    <LineRef>Line:N1:LOC</LineRef>
                    <DirectionRef/>
                    <FramedVehicleJourneyRef><DataFrameRef>T</DataFrameRef></FramedVehicleJourneyRef>
                    <DirectionName>R</DirectionName>
                    {journey}
                </EstimatedVehicleJourney>
            </EstimatedJourneyVersionFrame>"
        )));
        store
    }

    fn call(order: u32, arrival: &str) -> String {
        format!(
            "<EstimatedCall><StopPointRef>S{order}</StopPointRef><Order>{order}</Order>{arrival}<Extensions/>\
            </EstimatedCall>"
        )
    }

    #[test]
    fn converts_journeys() {
        let calls = [call(1, "<ExpectedArrivalTime>2026-12-21T23:01:00+01:00</ExpectedArrivalTime>"), call(2, "")];
        let store = store(&format!("<VehicleRef>633</VehicleRef><EstimatedCalls>{}</EstimatedCalls>", calls.concat()));
        assert_eq!(
            serde_json::to_value(store.feed(RECORDED_AT)).unwrap()["entity"],
            serde_json::json!([{
                "id": "ET:T",
                "tripUpdate": {
                    "trip": {
                        "tripId": "T",
                        "scheduleRelationship": "SCHEDULED",
                        "routeId": "Line:N1",
                        "directionId": 1,
                    },
                    "stopTimeUpdate": [{
                        "stopSequence": 1,
                        "arrival": { "time": "1797890460" },
                        "departure": { "time": "1797890460" },
                        "stopId": "S1",
                        "scheduleRelationship": "SCHEDULED",
                    }],
                    "vehicle": { "id": "633", "label": "633" },
                    "timestamp": "1797890400",
                },
            }])
        );
    }

    #[test]
    fn ignores_journeys_without_arrivals() {
        for journey in ["", "<EstimatedCalls/>", &format!("<EstimatedCalls>{}</EstimatedCalls>", call(1, ""))] {
            assert!(store(journey).feed(RECORDED_AT).entity.is_empty());
        }
    }

    #[test]
    fn sweeps_stale_trip_updates() {
        let kept = |store: &Store, now| {
            store.sweep(now);
            store.trip_updates.lock().unwrap().len() == 1
        };
        let arriving = |time: &str| {
            let arrival = format!("<ExpectedArrivalTime>{time}</ExpectedArrivalTime>");
            store(&format!("<EstimatedCalls>{}</EstimatedCalls>", call(1, &arrival)))
        };

        let arrived = arriving("2026-12-21T23:00:00+01:00");
        assert!(kept(&arrived, RECORDED_AT + MAX_AGE - 1));
        assert!(!kept(&arrived, RECORDED_AT + MAX_AGE));

        // Arrives after an hour: outlives the maximum age
        let running = arriving("2026-12-22T00:00:00+01:00");
        assert!(kept(&running, RECORDED_AT + 3600 + LAST_ARRIVAL_MARGIN));
        assert!(!kept(&running, RECORDED_AT + 3600 + LAST_ARRIVAL_MARGIN + 1));
    }
}
