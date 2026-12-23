// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared bounded, partial-failure printer discovery for the CLI and API.

use crate::{
    output::Warning,
    transport::{self, NativeDevice},
};
use mb_printer_core::capabilities;
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum DiscoveryTransport {
    Usb,
    Serial,
    Network,
    Ble,
    Rfcomm,
}

#[derive(Debug, Clone)]
pub struct DiscoveryOptions {
    pub via: Vec<DiscoveryTransport>,
    pub timeout: Duration,
    pub probe: bool,
    pub include_unknown: bool,
    pub max_services: u16,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            via: Vec::new(),
            timeout: Duration::from_secs(3),
            probe: false,
            include_unknown: false,
            max_services: 64,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryCandidate {
    #[serde(skip)]
    pub device: NativeDevice,
    pub transport: String,
    pub endpoint: String,
    pub name: Option<String>,
    pub model: Option<String>,
    /// Resolved IP addresses advertised with a network discovery result.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    pub confidence: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<serde_json::Value>,
}

#[derive(Debug, Default)]
pub struct DiscoveryReport {
    pub candidates: Vec<DiscoveryCandidate>,
    pub warnings: Vec<Warning>,
}

fn requested(requested: &[DiscoveryTransport], transport: DiscoveryTransport) -> bool {
    requested.is_empty() || requested.contains(&transport)
}

/// Model identities verified for USB printer-class devices whose descriptor
/// strings are too generic for name-based catalogue detection.
const USB_PRINTER_MODELS: &[((u16, u16), &str)] = &[((0x0483, 0x5740), "m110s")];

pub fn model_for_device(device: &NativeDevice) -> Option<String> {
    model_before_usb_fingerprint(device).or_else(|| {
        // The USB-capable M110S uses ST's generic Virtual COM VID/PID and
        // commonly exposes only "USB Composite Device" as its product
        // string, so it cannot be identified by the earlier techniques.
        let identity = (device.vendor_id?, device.product_id?);
        (device.transport == "usb" && device.usb_printer_class)
            .then(|| {
                USB_PRINTER_MODELS
                    .iter()
                    .find_map(|(usb_id, model)| (*usb_id == identity).then_some(*model))
                    .and_then(capabilities::by_id)
                    .map(|definition| definition.id)
            })
            .flatten()
    })
}

/// Apply identity techniques from strongest/most portable to weakest. Hardware
/// fingerprints are intentionally excluded so callers can live-probe first.
fn model_before_usb_fingerprint(device: &NativeDevice) -> Option<String> {
    let ieee1284_model = device.ieee1284_device_id.as_deref().and_then(|identity| {
        identity.split(';').find_map(|field| {
            let (key, value) = field.split_once(':')?;
            matches!(key.trim().to_ascii_uppercase().as_str(), "MDL" | "MODEL")
                .then_some(value.trim())
        })
    });

    ieee1284_model
        .and_then(capabilities::detect)
        .or_else(|| device.name.as_deref().and_then(capabilities::detect))
        .or_else(|| device.probed_model.as_deref().and_then(capabilities::by_id))
        .or_else(|| {
            matches!(device.transport.as_str(), "ble" | "usb")
                .then(|| {
                    [device.name.as_deref(), device.serial_number.as_deref()]
                        .into_iter()
                        .flatten()
                        .find_map(crate::phomemo_identity::model_for_serial)
                        .and_then(capabilities::by_id)
                })
                .flatten()
        })
        .map(|definition| definition.id)
}

fn candidate(device: NativeDevice, status: Option<serde_json::Value>) -> DiscoveryCandidate {
    let model = model_for_device(&device);
    #[cfg(feature = "network")]
    let addresses = device
        .network
        .as_ref()
        .map(|details| details.addresses.clone())
        .unwrap_or_default();
    #[cfg(not(feature = "network"))]
    let addresses = Vec::new();
    let endpoint = match device.transport.as_str() {
        "serial" => format!("serial:{}", device.address),
        "ble" => format!("ble:{}", device.address),
        "rfcomm" => format!("rfcomm:{}", device.address),
        _ => device.address.clone(),
    };
    DiscoveryCandidate {
        transport: device.transport.clone(),
        endpoint,
        name: device.name.clone(),
        addresses,
        confidence: if model.is_some() {
            "model-match"
        } else {
            "printer-class"
        },
        model,
        device,
        status,
    }
}

pub async fn discover(options: DiscoveryOptions) -> DiscoveryReport {
    #[allow(unused_variables)]
    let explicit = !options.via.is_empty();
    let mut native_tasks: Vec<(
        &'static str,
        tokio::task::JoinHandle<std::io::Result<Vec<NativeDevice>>>,
    )> = Vec::new();
    if requested(&options.via, DiscoveryTransport::Serial) {
        let include_unknown = options.include_unknown;
        native_tasks.push((
            "serial",
            tokio::task::spawn_blocking(move || transport::discover_serial(include_unknown)),
        ));
    }
    #[cfg(feature = "usb")]
    if requested(&options.via, DiscoveryTransport::Usb) {
        let include_unknown = options.include_unknown;
        let probe = options.probe;
        native_tasks.push((
            "usb",
            tokio::task::spawn_blocking(move || {
                let mut devices = transport::usb::discover(include_unknown)?;
                if probe {
                    for device in &mut devices {
                        if model_before_usb_fingerprint(device).is_some() {
                            continue;
                        }
                        let Ok(Some(serial)) = transport::usb::probe_phomemo_serial(device) else {
                            continue;
                        };
                        device.probed_model =
                            crate::phomemo_identity::model_for_serial(&serial).map(str::to_owned);
                        device.serial_number = Some(serial);
                    }
                }
                Ok(devices)
            }),
        ));
    }
    #[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
    if requested(&options.via, DiscoveryTransport::Rfcomm) {
        native_tasks.push((
            "rfcomm",
            tokio::task::spawn_blocking(transport::discover_rfcomm),
        ));
    }

    #[cfg(feature = "network")]
    let network = requested(&options.via, DiscoveryTransport::Network).then(|| {
        let timeout_ms = u64::try_from(options.timeout.as_millis()).unwrap_or(10_000);
        let maximum_services = usize::from(options.max_services);
        tokio::task::spawn_blocking(move || {
            let options = crate::network::DiscoveryOptions {
                timeout_ms,
                maximum_services,
            };
            crate::network::discover(options)
        })
    });

    #[cfg(feature = "bluetooth")]
    let ble = requested(&options.via, DiscoveryTransport::Ble).then(|| {
        let timeout = options.timeout;
        tokio::spawn(async move { transport::bluetooth::discover(timeout).await })
    });

    let mut report = DiscoveryReport::default();
    for (source, task) in native_tasks {
        match tokio::time::timeout(options.timeout, task).await {
            Ok(Ok(Ok(devices))) => report
                .candidates
                .extend(devices.into_iter().map(|device| candidate(device, None))),
            Ok(Ok(Err(error))) => report.warnings.push(Warning {
                code: format!("{source}-discovery-failed"),
                message: error.to_string(),
                source: Some(source.into()),
            }),
            Ok(Err(error)) => report.warnings.push(Warning {
                code: "discovery-task-failed".into(),
                message: error.to_string(),
                source: Some(source.into()),
            }),
            Err(_) => report.warnings.push(Warning {
                code: "discovery-timeout".into(),
                message: format!("{source} discovery exceeded {:?}", options.timeout),
                source: Some(source.into()),
            }),
        }
    }

    #[cfg(feature = "network")]
    if let Some(task) = network {
        match tokio::time::timeout(options.timeout + Duration::from_millis(100), task).await {
            Ok(Ok(Ok(devices))) => {
                // Preserve discovery before starting optional live probes. A
                // slow or unreachable IPP endpoint must not erase DNS-SD
                // candidates that were already found.
                report.candidates.extend(
                    devices
                        .iter()
                        .cloned()
                        .map(|device| candidate(device, None)),
                );

                if options.probe && !devices.is_empty() {
                    use futures_util::{StreamExt, stream};

                    let timeout = options.timeout;
                    let probes = stream::iter(devices.into_iter().map(|device| async move {
                        tokio::task::spawn_blocking(move || crate::network::probe(device, timeout))
                            .await
                    }))
                    .buffer_unordered(8)
                    .collect::<Vec<_>>();

                    match tokio::time::timeout(options.timeout, probes).await {
                        Ok(statuses) => {
                            for status in statuses.into_iter().flatten() {
                                let endpoint = &status.device.address;
                                if let Some(found) = report
                                    .candidates
                                    .iter_mut()
                                    .find(|candidate| candidate.endpoint == *endpoint)
                                {
                                    found.status = Some(serde_json::json!({
                                        "reachable": status.reachable,
                                        "printerState": status.printer_state,
                                        "reasons": status.reasons,
                                        "mediaReady": status.media_ready,
                                        "error": status.error,
                                    }));
                                }
                            }
                        }
                        Err(_) => report.warnings.push(Warning {
                            code: "network-probe-timeout".into(),
                            message: format!(
                                "network status probing exceeded {:?}",
                                options.timeout
                            ),
                            source: Some("network".into()),
                        }),
                    }
                }
            }
            Ok(Ok(Err(error))) => report.warnings.push(Warning {
                code: "network-discovery-failed".into(),
                message: error,
                source: Some("network".into()),
            }),
            Ok(Err(error)) => report.warnings.push(Warning {
                code: "discovery-task-failed".into(),
                message: error.to_string(),
                source: Some("network".into()),
            }),
            Err(_) => report.warnings.push(Warning {
                code: "discovery-timeout".into(),
                message: format!("network discovery exceeded {:?}", options.timeout),
                source: Some("network".into()),
            }),
        }
    }
    #[cfg(not(feature = "network"))]
    if explicit && requested(&options.via, DiscoveryTransport::Network) {
        report.warnings.push(Warning {
            code: "not-compiled".into(),
            message: "network discovery is not included in this build".into(),
            source: Some("network".into()),
        });
    }

    #[cfg(feature = "bluetooth")]
    if let Some(task) = ble {
        // Allow a small cleanup window after the scan deadline for reading
        // cached peripheral properties and stopping each adapter scan.
        match tokio::time::timeout(options.timeout + Duration::from_millis(250), task).await {
            Ok(Ok(Ok(devices))) => report.candidates.extend(
                devices
                    .into_iter()
                    .filter(|device| options.include_unknown || model_for_device(device).is_some())
                    .map(|device| candidate(device, None)),
            ),
            Ok(Ok(Err(error))) => report.warnings.push(Warning {
                code: "bluetooth-discovery-failed".into(),
                message: error.to_string(),
                source: Some("ble".into()),
            }),
            Ok(Err(error)) => report.warnings.push(Warning {
                code: "discovery-task-failed".into(),
                message: error.to_string(),
                source: Some("ble".into()),
            }),
            Err(_) => report.warnings.push(Warning {
                code: "discovery-timeout".into(),
                message: format!("Bluetooth discovery exceeded {:?}", options.timeout),
                source: Some("ble".into()),
            }),
        }
    }
    #[cfg(not(feature = "bluetooth"))]
    if explicit && requested(&options.via, DiscoveryTransport::Ble) {
        report.warnings.push(Warning {
            code: "not-compiled".into(),
            message: "BLE discovery is not included in this build".into(),
            source: Some("ble".into()),
        });
    }

    #[cfg(not(feature = "usb"))]
    if explicit && requested(&options.via, DiscoveryTransport::Usb) {
        report.warnings.push(Warning {
            code: "not-compiled".into(),
            message: "USB discovery is not included in this build".into(),
            source: Some("usb".into()),
        });
    }
    #[cfg(not(all(feature = "bluetooth-linux", target_os = "linux")))]
    if explicit && requested(&options.via, DiscoveryTransport::Rfcomm) {
        report.warnings.push(Warning {
            code: "not-supported".into(),
            message: "RFCOMM discovery requires a bluetooth-linux build on Linux".into(),
            source: Some("rfcomm".into()),
        });
    }

    report.candidates.sort_by(|left, right| {
        (&left.transport, &left.endpoint).cmp(&(&right.transport, &right.endpoint))
    });
    report
        .candidates
        .dedup_by(|left, right| left.endpoint == right.endpoint);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[cfg(not(feature = "network"))]
    async fn explicitly_unavailable_backend_is_a_structured_warning() {
        let report = discover(DiscoveryOptions {
            via: vec![DiscoveryTransport::Network],
            timeout: Duration::from_millis(10),
            ..DiscoveryOptions::default()
        })
        .await;
        assert!(report.candidates.is_empty());
        assert_eq!(report.warnings[0].code, "not-compiled");
        assert_eq!(report.warnings[0].source.as_deref(), Some("network"));
    }

    #[test]
    #[cfg(feature = "network")]
    fn network_candidate_exposes_resolved_addresses() {
        let device = NativeDevice {
            transport: "ipp".into(),
            address: "ipp://labels.local.:631/ipp/print".into(),
            name: Some("Labels".into()),
            usb_printer_class: false,
            probed_model: None,
            vendor_id: None,
            product_id: None,
            serial_number: None,
            ieee1284_device_id: None,
            network: Some(crate::network::NetworkDiscoveryDetails {
                scheme: "ipp".into(),
                host: "labels.local.".into(),
                port: 631,
                resource: "/ipp/print".into(),
                addresses: vec!["192.0.2.10".into(), "2001:db8::10".into()],
                service_name: "Labels._ipp._tcp.local.".into(),
                make_and_model: None,
            }),
        };

        let candidate = candidate(device, None);
        assert_eq!(candidate.addresses, ["192.0.2.10", "2001:db8::10"]);
        let json = serde_json::to_value(candidate).unwrap();
        assert_eq!(json["addresses"][0], "192.0.2.10");
    }

    #[test]
    fn ble_serial_advertisement_maps_to_m110() {
        let device = NativeDevice {
            transport: "ble".into(),
            address: "D3:8C:9F:86:F4:AA".into(),
            name: Some("Q199G4130440005".into()),
            usb_printer_class: false,
            probed_model: None,
            vendor_id: None,
            product_id: None,
            serial_number: None,
            ieee1284_device_id: None,
            #[cfg(feature = "network")]
            network: None,
        };

        assert_eq!(model_for_device(&device).as_deref(), Some("m110"));
    }

    #[test]
    fn generic_m110s_usb_identity_maps_by_vid_and_pid() {
        let device = NativeDevice {
            transport: "usb".into(),
            address: "usb-device:0483:5740:001:062".into(),
            name: Some("USB Composite Device".into()),
            usb_printer_class: true,
            probed_model: None,
            vendor_id: Some(0x0483),
            product_id: Some(0x5740),
            serial_number: Some("1234567890ABCDEF".into()),
            ieee1284_device_id: None,
            #[cfg(feature = "network")]
            network: None,
        };

        assert_eq!(model_for_device(&device).as_deref(), Some("m110s"));

        let mut unrelated_virtual_com_device = device;
        unrelated_virtual_com_device.usb_printer_class = false;
        assert_eq!(model_for_device(&unrelated_virtual_com_device), None);
    }

    #[test]
    fn identity_techniques_are_incremental_and_ordered() {
        let mut device = NativeDevice {
            transport: "usb".into(),
            address: "usb-device:0483:5740:001:062".into(),
            name: Some("USB Composite Device".into()),
            usb_printer_class: true,
            probed_model: Some("m110s".into()),
            vendor_id: Some(0x0483),
            product_id: Some(0x5740),
            serial_number: Some("1234567890ABCDEF".into()),
            ieee1284_device_id: Some("MFG:Phomemo;MDL:M110;CMD:RASTER;".into()),
            #[cfg(feature = "network")]
            network: None,
        };

        // Standards-based identity wins over a probe and hardware fallback.
        assert_eq!(model_for_device(&device).as_deref(), Some("m110"));
        device.ieee1284_device_id = None;
        assert_eq!(model_for_device(&device).as_deref(), Some("m110s"));
        device.probed_model = None;
        device.serial_number = Some("Q199G4130440005".into());
        assert_eq!(model_for_device(&device).as_deref(), Some("m110"));
        device.serial_number = Some("unknown".into());
        assert_eq!(model_for_device(&device).as_deref(), Some("m110s"));
    }
}
