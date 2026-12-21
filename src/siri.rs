//! Client for the SIRI SOAP API of Limoges Métropole.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use quick_xml::escape::escape;
use reqwest::{Client, header};
use serde::{Deserialize, de::DeserializeOwned};
use uuid::Uuid;

const API_URL: &str = "https://api.okina.fr/gateway/nam/realtime/anshar/ws/services/?datasetId=CA_LIMOGES_METROPOLE";
const REQUESTOR_REF: &str = "opendata";
const TIMEOUT: Duration = Duration::from_secs(10);

// Namespace prefixes are ignored when deserializing.

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Envelope<T> {
    body: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Response<T> {
    answer: T,
}

// --- LinesDiscovery

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LinesDiscoveryBody {
    lines_discovery_response: Response<LinesDiscoveryAnswer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LinesDiscoveryAnswer {
    #[serde(default)]
    annotated_line_ref: Vec<AnnotatedLine>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AnnotatedLine {
    line_ref: String,
    #[serde(default)]
    monitored: bool,
}

// --- GetEstimatedTimetable

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EstimatedTimetableBody {
    get_estimated_timetable_response: Response<EstimatedTimetableAnswer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EstimatedTimetableAnswer {
    estimated_timetable_delivery: EstimatedTimetableDelivery,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct EstimatedTimetableDelivery {
    #[serde(default)]
    estimated_journey_version_frame: Vec<JourneyFrame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct JourneyFrame {
    pub recorded_at_time: Timestamp,
    #[serde(default)]
    pub estimated_vehicle_journey: Vec<VehicleJourney>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct VehicleJourney {
    /// The GTFS route id, followed by `:LOC`.
    pub line_ref: String,
    /// `A` (outbound) or `R` (inbound).
    pub direction_name: Option<String>,
    pub framed_vehicle_journey_ref: FramedVehicleJourneyRef,
    pub vehicle_ref: Option<String>,
    #[serde(default)]
    pub estimated_calls: EstimatedCalls,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct FramedVehicleJourneyRef {
    /// The GTFS trip id.
    pub data_frame_ref: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EstimatedCalls {
    #[serde(default)]
    pub estimated_call: Vec<EstimatedCall>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct EstimatedCall {
    /// The GTFS stop id.
    pub stop_point_ref: String,
    pub order: u32,
    pub expected_arrival_time: Option<Timestamp>,
}

// --- Requests

/// Fetches the refs of the lines that are monitored in realtime.
pub async fn fetch_monitored_lines(client: &Client) -> Result<Vec<String>> {
    let content = format!(
        r#"<sw:LinesDiscovery xmlns:sw="http://wsdl.siri.org.uk" xmlns:siri="http://www.siri.org.uk/siri">
            <Request>{}</Request>
            <RequestExtension/>
        </sw:LinesDiscovery>"#,
        request_info()
    );
    parse_monitored_lines(&request(client, &content).await?)
}

/// Fetches the estimated timetable of the given lines.
pub async fn fetch_estimated_timetable(client: &Client, line_refs: &[String]) -> Result<Vec<JourneyFrame>> {
    let lines: String = line_refs
        .iter()
        .map(|line_ref| {
            format!("<siri:LineDirection><siri:LineRef>{}</siri:LineRef></siri:LineDirection>", escape(line_ref))
        })
        .collect();
    let content = format!(
        r#"<sw:GetEstimatedTimetable xmlns:sw="http://wsdl.siri.org.uk" xmlns:siri="http://www.siri.org.uk/siri">
            <ServiceRequestInfo>{}</ServiceRequestInfo>
            <Request version="2.0:FR-IDF-2.4">
                <siri:Lines>{lines}</siri:Lines>
            </Request>
            <RequestExtension/>
        </sw:GetEstimatedTimetable>"#,
        request_info()
    );
    parse_estimated_timetable(&request(client, &content).await?)
}

fn request_info() -> String {
    format!(
        "<siri:RequestTimestamp>{:.3}</siri:RequestTimestamp>\
        <siri:RequestorRef>{REQUESTOR_REF}</siri:RequestorRef>\
        <siri:MessageIdentifier>{}</siri:MessageIdentifier>",
        Timestamp::now(),
        Uuid::new_v4()
    )
}

/// Sends the given SOAP body content; returns the raw response.
async fn request(client: &Client, content: &str) -> Result<String> {
    let envelope = format!(
        r#"<S:Envelope xmlns:S="http://schemas.xmlsoap.org/soap/envelope/"><S:Body>{content}</S:Body></S:Envelope>"#
    );
    let response = client
        .post(API_URL)
        .header(header::CONTENT_TYPE, "application/xml")
        .body(envelope)
        .timeout(TIMEOUT)
        .send()
        .await?;

    if !response.status().is_success() {
        bail!("Unable to query the SIRI API (HTTP {})", response.status().as_u16());
    }

    Ok(response.text().await?)
}

fn parse_monitored_lines(xml: &str) -> Result<Vec<String>> {
    let body: LinesDiscoveryBody = parse(xml)?;
    let lines = body.lines_discovery_response.answer.annotated_line_ref;
    Ok(lines.into_iter().filter(|line| line.monitored).map(|line| line.line_ref).collect())
}

fn parse_estimated_timetable(xml: &str) -> Result<Vec<JourneyFrame>> {
    let body: EstimatedTimetableBody = parse(xml)?;
    let delivery = body.get_estimated_timetable_response.answer.estimated_timetable_delivery;
    Ok(delivery.estimated_journey_version_frame)
}

fn parse<T: DeserializeOwned>(xml: &str) -> Result<T> {
    let envelope: Envelope<T> = quick_xml::de::from_str(xml).context("Unexpected SIRI response")?;
    Ok(envelope.body)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Parses frames, given as the XML content of the delivery.
    pub fn frames(content: &str) -> Vec<JourneyFrame> {
        parse_estimated_timetable(&format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
            <soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/">
                <soapenv:Header/>
                <soapenv:Body>
                    <GetEstimatedTimetableResponse xmlns="http://wsdl.siri.org.uk">
                        <ServiceDeliveryInfo xmlns=""/>
                        <Answer xmlns="">
                            <siri:EstimatedTimetableDelivery xmlns:siri="http://www.siri.org.uk/siri" version="2.0">
                                <siri:ResponseTimestamp>2026-12-21T23:00:00.546510705+01:00</siri:ResponseTimestamp>
                                {content}
                            </siri:EstimatedTimetableDelivery>
                        </Answer>
                    </GetEstimatedTimetableResponse>
                </soapenv:Body>
            </soapenv:Envelope>"#
        ))
        .unwrap()
    }

    fn lines(content: &str) -> Vec<String> {
        parse_monitored_lines(&format!(
            r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/">
                <soapenv:Body>
                    <LinesDiscoveryResponse xmlns="http://wsdl.siri.org.uk">
                        <Answer xmlns=""><Status>true</Status>{content}</Answer>
                        <AnswerExtension xmlns=""/>
                    </LinesDiscoveryResponse>
                </soapenv:Body>
            </soapenv:Envelope>"#
        ))
        .unwrap()
    }

    #[test]
    fn keeps_monitored_lines() {
        let line = |id, monitored| {
            format!(
                "<AnnotatedLineRef><LineRef>{id}</LineRef><LineName>A &lt;&gt; B</LineName>\
                <Monitored>{monitored}</Monitored></AnnotatedLineRef>"
            )
        };
        assert!(lines("").is_empty());
        assert_eq!(lines(&line("N1", true)), ["N1"]);
        assert_eq!(lines(&[line("N1", true), line("N2", false), line("N3", true)].concat()), ["N1", "N3"]);
    }

    #[test]
    fn accepts_empty_timetables() {
        assert!(frames("").is_empty());
        let frames = frames(
            "<EstimatedJourneyVersionFrame><RecordedAtTime>2026-12-21T23:00:00+01:00</RecordedAtTime>\
            </EstimatedJourneyVersionFrame>",
        );
        assert!(frames[0].estimated_vehicle_journey.is_empty());
    }

    #[test]
    fn rejects_soap_faults() {
        let fault = "<S:Envelope><S:Body><S:Fault><faultstring>Oops</faultstring></S:Fault></S:Body></S:Envelope>";
        assert!(parse_monitored_lines(fault).is_err());
        assert!(parse_estimated_timetable(fault).is_err());
    }
}
