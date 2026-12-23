// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native file, TCP, serial-device and capture transports.
use mb_printer_core::protocol::Plan;
use mb_printer_native::{
    NotificationSupport, Transport, TransportError, TransportErrorKind, TransportFuture,
    WaitOutcome, WriteKind,
};
use serde::Serialize;
use std::{
    fs::File,
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::Path,
    thread,
    time::Duration,
};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PhysicalEvent {
    Subscribe,
    Write { bytes: Vec<u8> },
    Delay { milliseconds: u64 },
    Wait { timeout_ms: u64 },
}

/// Wraps a blocking transport failure in the SDK's redacted error type.
fn transport_error(error: impl std::fmt::Display) -> TransportError {
    TransportError::new(TransportErrorKind::Io, error.to_string())
}

/// Drives one asynchronous transport operation from a synchronous device path.
///
/// The ambient runtime is borrowed whenever there is one, so transports that
/// own runtime resources (BLE peripherals, timers) keep working. On a
/// multi-threaded runtime the call is wrapped in `block_in_place` so blocking a
/// worker thread never starves the scheduler; outside any runtime a private
/// single-threaded runtime is built for the call.
pub fn block_on<F: std::future::Future>(future: F) -> Result<F::Output, String> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return Ok(
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread {
                handle.block_on(future)
            } else {
                tokio::task::block_in_place(|| handle.block_on(future))
            },
        );
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())
        .map(|runtime| runtime.block_on(future))
}

/// Milliseconds observed by capture transports, saturating on overflow.
fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

pub struct CaptureTransport {
    pub payload_limit: usize,
    pub events: Vec<PhysicalEvent>,
    pub response: Option<Vec<u8>>,
}
impl CaptureTransport {
    pub fn new(payload_limit: usize) -> Self {
        Self {
            payload_limit: payload_limit.max(1),
            events: vec![],
            response: None,
        }
    }
}
impl Transport for CaptureTransport {
    fn payload_limit(&self) -> usize {
        self.payload_limit
    }
    fn subscribe_notifications(
        &mut self,
    ) -> TransportFuture<'_, Result<NotificationSupport, TransportError>> {
        Box::pin(async move {
            self.events.push(PhysicalEvent::Subscribe);
            Ok(NotificationSupport::Subscribed)
        })
    }
    fn write<'a>(
        &'a mut self,
        b: &'a [u8],
        _: WriteKind,
    ) -> TransportFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            self.events.push(PhysicalEvent::Write { bytes: b.to_vec() });
            Ok(())
        })
    }
    // A capture never sleeps; the delay is recorded as a physical event.
    fn delay(&mut self, duration: Duration) -> TransportFuture<'_, ()> {
        Box::pin(async move {
            self.events.push(PhysicalEvent::Delay {
                milliseconds: duration_millis(duration),
            });
        })
    }
    fn wait_response(
        &mut self,
        timeout: Duration,
    ) -> TransportFuture<'_, Result<WaitOutcome, TransportError>> {
        Box::pin(async move {
            self.events.push(PhysicalEvent::Wait {
                timeout_ms: duration_millis(timeout),
            });
            Ok(self
                .response
                .clone()
                .map_or(WaitOutcome::Timeout, WaitOutcome::Response))
        })
    }
    fn disconnect(&mut self) -> TransportFuture<'_, Result<(), TransportError>> {
        Box::pin(async { Ok(()) })
    }
}

pub struct WriteTransport {
    writer: Box<dyn Write + Send>,
    payload_limit: usize,
}
impl WriteTransport {
    pub fn file(path: &Path, payload_limit: usize) -> io::Result<Self> {
        Ok(Self {
            writer: Box::new(File::create(path)?),
            payload_limit,
        })
    }
}
impl Transport for WriteTransport {
    fn payload_limit(&self) -> usize {
        self.payload_limit
    }
    fn subscribe_notifications(
        &mut self,
    ) -> TransportFuture<'_, Result<NotificationSupport, TransportError>> {
        Box::pin(async { Ok(NotificationSupport::Unavailable) })
    }
    fn write<'a>(
        &'a mut self,
        b: &'a [u8],
        _: WriteKind,
    ) -> TransportFuture<'a, Result<(), TransportError>> {
        Box::pin(async move { self.writer.write_all(b).map_err(transport_error) })
    }
    fn delay(&mut self, duration: Duration) -> TransportFuture<'_, ()> {
        Box::pin(async move { thread::sleep(duration) })
    }
    fn wait_response(
        &mut self,
        _: Duration,
    ) -> TransportFuture<'_, Result<WaitOutcome, TransportError>> {
        Box::pin(async { Ok(WaitOutcome::Unavailable) })
    }
    fn disconnect(&mut self) -> TransportFuture<'_, Result<(), TransportError>> {
        Box::pin(async move { self.writer.flush().map_err(transport_error) })
    }
}

pub struct SerialTransport {
    port: Box<dyn serialport::SerialPort>,
    payload_limit: usize,
}
impl SerialTransport {
    pub fn open(path: &Path, baud: u32, payload_limit: usize) -> io::Result<Self> {
        let port = serialport::new(path.to_string_lossy(), baud)
            .timeout(Duration::from_millis(500))
            .open()
            .map_err(io::Error::other)?;
        Ok(Self {
            port,
            payload_limit,
        })
    }
}
impl Transport for SerialTransport {
    fn payload_limit(&self) -> usize {
        self.payload_limit
    }
    fn subscribe_notifications(
        &mut self,
    ) -> TransportFuture<'_, Result<NotificationSupport, TransportError>> {
        Box::pin(async { Ok(NotificationSupport::Unavailable) })
    }
    fn write<'a>(
        &'a mut self,
        b: &'a [u8],
        _: WriteKind,
    ) -> TransportFuture<'a, Result<(), TransportError>> {
        Box::pin(async move { self.port.write_all(b).map_err(transport_error) })
    }
    fn delay(&mut self, duration: Duration) -> TransportFuture<'_, ()> {
        Box::pin(async move { thread::sleep(duration) })
    }
    fn wait_response(
        &mut self,
        timeout: Duration,
    ) -> TransportFuture<'_, Result<WaitOutcome, TransportError>> {
        Box::pin(async move {
            self.port.set_timeout(timeout).map_err(transport_error)?;
            let mut b = vec![0; 4096];
            match self.port.read(&mut b) {
                Ok(0) => Ok(WaitOutcome::Unavailable),
                Ok(n) => {
                    b.truncate(n);
                    Ok(WaitOutcome::Response(b))
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    Ok(WaitOutcome::Timeout)
                }
                Err(e) => Err(transport_error(e)),
            }
        })
    }
    fn disconnect(&mut self) -> TransportFuture<'_, Result<(), TransportError>> {
        Box::pin(async move { self.port.flush().map_err(transport_error) })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NativeDevice {
    pub transport: String,
    pub address: String,
    pub name: Option<String>,
    /// Internal discovery evidence; omitted from the stable JSON contract.
    #[serde(skip)]
    pub usb_printer_class: bool,
    /// Model learned from an explicit, read-only live probe.
    #[serde(skip)]
    pub probed_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ieee1284_device_id: Option<String>,
    #[cfg(feature = "network")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<crate::network::NetworkDiscoveryDetails>,
}
fn serial_port_is_present(name: &str) -> bool {
    #[cfg(unix)]
    {
        Path::new(name).exists()
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        true
    }
}
pub fn discover_native() -> io::Result<Vec<NativeDevice>> {
    discover_native_with_options(true)
}

/// Discover native endpoints while optionally excluding unclassified USB and
/// serial devices from the normal user-facing result set.
pub fn discover_native_with_options(include_unknown: bool) -> io::Result<Vec<NativeDevice>> {
    #[allow(unused_mut)]
    let mut found = discover_serial(include_unknown)?;
    #[cfg(feature = "usb")]
    found.extend(usb::discover(include_unknown)?);
    #[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
    found.extend(discover_rfcomm()?);
    Ok(found)
}

pub fn discover_serial(include_unknown: bool) -> io::Result<Vec<NativeDevice>> {
    Ok(serialport::available_ports()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|port| serial_port_is_present(&port.port_name))
        .filter_map(|port| {
            let (name, vendor_id, product_id, serial_number) = match port.port_type {
                serialport::SerialPortType::UsbPort(info) => (
                    info.product.or(info.manufacturer),
                    Some(info.vid),
                    Some(info.pid),
                    info.serial_number,
                ),
                _ => (None, None, None, None),
            };
            let likely_printer = name.as_deref().is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                ["printer", "brother", "dymo", "zebra", "munbyn", "label"]
                    .iter()
                    .any(|needle| name.contains(needle))
            });
            (include_unknown || likely_printer).then_some(NativeDevice {
                transport: "serial".into(),
                address: port.port_name,
                name,
                usb_printer_class: false,
                probed_model: None,
                vendor_id,
                product_id,
                serial_number,
                ieee1284_device_id: None,
                #[cfg(feature = "network")]
                network: None,
            })
        })
        .collect())
}

#[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
pub fn discover_rfcomm() -> io::Result<Vec<NativeDevice>> {
    Ok(mb_printer_native::transports::rfcomm::discover_paired()
        .map_err(io::Error::other)?
        .into_iter()
        .map(|device| NativeDevice {
            transport: "rfcomm".into(),
            address: device.address,
            name: Some(device.name),
            usb_printer_class: false,
            probed_model: None,
            vendor_id: None,
            product_id: None,
            serial_number: None,
            ieee1284_device_id: None,
            #[cfg(feature = "network")]
            network: None,
        })
        .collect())
}

#[cfg(feature = "bluetooth")]
pub mod bluetooth {
    use super::*;
    use btleplug::{
        api::{
            Central, CharPropFlags, Characteristic, Manager as _, Peripheral as _, ScanFilter,
            ValueNotification, WriteType,
        },
        platform::{Manager, Peripheral},
    };
    use futures_util::{Stream, StreamExt};
    use std::pin::Pin;
    pub async fn discover(scan_timeout: Duration) -> io::Result<Vec<NativeDevice>> {
        let deadline = tokio::time::Instant::now() + scan_timeout;
        let manager = Manager::new().await.map_err(io::Error::other)?;
        let adapters = manager.adapters().await.map_err(io::Error::other)?;
        let mut found = Vec::new();
        for adapter in &adapters {
            adapter
                .start_scan(ScanFilter::default())
                .await
                .map_err(io::Error::other)?;
        }
        tokio::time::sleep_until(deadline).await;
        for adapter in adapters {
            for peripheral in adapter.peripherals().await.map_err(io::Error::other)? {
                let properties = peripheral.properties().await.map_err(io::Error::other)?;
                found.push(NativeDevice {
                    transport: "ble".into(),
                    address: peripheral.address().to_string(),
                    name: properties.and_then(|p| p.local_name),
                    usb_printer_class: false,
                    probed_model: None,
                    vendor_id: None,
                    product_id: None,
                    serial_number: None,
                    ieee1284_device_id: None,
                    #[cfg(feature = "network")]
                    network: None,
                });
            }
            adapter.stop_scan().await.map_err(io::Error::other)?;
        }
        Ok(found)
    }
    pub struct BleTransport {
        peripheral: Peripheral,
        write: Characteristic,
        notify: Option<Characteristic>,
        notifications: Option<Pin<Box<dyn Stream<Item = ValueNotification> + Send>>>,
        payload_limit: usize,
    }
    impl BleTransport {
        pub async fn connect(address: &str, user_cap: usize) -> io::Result<Self> {
            Self::connect_with_reported_limit(address, user_cap, None).await
        }
        /// `reported_write_limit` is supplied by platform adapters that expose
        /// the negotiated write size. Btleplug does not expose it uniformly.
        pub async fn connect_with_reported_limit(
            address: &str,
            user_cap: usize,
            reported_write_limit: Option<usize>,
        ) -> io::Result<Self> {
            let manager = Manager::new().await.map_err(io::Error::other)?;
            for adapter in manager.adapters().await.map_err(io::Error::other)? {
                adapter
                    .start_scan(ScanFilter::default())
                    .await
                    .map_err(io::Error::other)?;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
                loop {
                    for peripheral in adapter.peripherals().await.map_err(io::Error::other)? {
                        if peripheral
                            .address()
                            .to_string()
                            .eq_ignore_ascii_case(address)
                        {
                            peripheral.connect().await.map_err(io::Error::other)?;
                            peripheral
                                .discover_services()
                                .await
                                .map_err(io::Error::other)?;
                            let chars = peripheral.characteristics();
                            let write = chars
                                .iter()
                                .find(|c| {
                                    c.properties.intersects(
                                        CharPropFlags::WRITE
                                            | CharPropFlags::WRITE_WITHOUT_RESPONSE,
                                    )
                                })
                                .cloned()
                                .ok_or_else(|| {
                                    io::Error::new(
                                        io::ErrorKind::NotFound,
                                        "BLE write characteristic not found",
                                    )
                                })?;
                            let notify = chars
                                .iter()
                                .find(|c| c.properties.contains(CharPropFlags::NOTIFY))
                                .cloned();
                            return Ok(Self {
                                peripheral,
                                write,
                                notify,
                                notifications: None,
                                payload_limit: crate::device::ble_payload_limit(
                                    user_cap,
                                    reported_write_limit,
                                    None,
                                ),
                            });
                        }
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "BLE peripheral not found",
            ))
        }
    }
    impl Transport for BleTransport {
        fn payload_limit(&self) -> usize {
            self.payload_limit
        }
        fn subscribe_notifications(
            &mut self,
        ) -> TransportFuture<'_, Result<NotificationSupport, TransportError>> {
            Box::pin(async move {
                let Some(characteristic) = self.notify.clone() else {
                    return Ok(NotificationSupport::Unavailable);
                };
                self.peripheral
                    .subscribe(&characteristic)
                    .await
                    .map_err(transport_error)?;
                self.notifications = Some(
                    self.peripheral
                        .notifications()
                        .await
                        .map_err(transport_error)?,
                );
                Ok(NotificationSupport::Subscribed)
            })
        }
        fn write<'a>(
            &'a mut self,
            b: &'a [u8],
            _: WriteKind,
        ) -> TransportFuture<'a, Result<(), TransportError>> {
            Box::pin(async move {
                let kind = if self
                    .write
                    .properties
                    .contains(CharPropFlags::WRITE_WITHOUT_RESPONSE)
                {
                    WriteType::WithoutResponse
                } else {
                    WriteType::WithResponse
                };
                self.peripheral
                    .write(&self.write, b, kind)
                    .await
                    .map_err(transport_error)
            })
        }
        fn delay(&mut self, duration: Duration) -> TransportFuture<'_, ()> {
            Box::pin(tokio::time::sleep(duration))
        }
        fn wait_response(
            &mut self,
            timeout: Duration,
        ) -> TransportFuture<'_, Result<WaitOutcome, TransportError>> {
            Box::pin(async move {
                let Some(stream) = self.notifications.as_mut() else {
                    return Ok(WaitOutcome::Unavailable);
                };
                match tokio::time::timeout(timeout, stream.next()).await {
                    Ok(Some(value)) => Ok(WaitOutcome::Response(value.value)),
                    Ok(None) => Ok(WaitOutcome::Unavailable),
                    Err(_) => Ok(WaitOutcome::Timeout),
                }
            })
        }
        fn disconnect(&mut self) -> TransportFuture<'_, Result<(), TransportError>> {
            Box::pin(async move {
                self.notifications = None;
                self.peripheral.disconnect().await.map_err(transport_error)
            })
        }
    }
}

#[cfg(feature = "usb")]
pub mod usb {
    use super::*;
    use rusb::{DeviceHandle, UsbContext as _};
    pub struct UsbTransport {
        handle: DeviceHandle<rusb::Context>,
        out: u8,
        input: Option<u8>,
        payload_limit: usize,
        timeout: Duration,
    }
    impl UsbTransport {
        pub fn open(
            vid: u16,
            pid: u16,
            interface: u8,
            out: u8,
            input: Option<u8>,
            payload_limit: usize,
        ) -> io::Result<Self> {
            let context = rusb::Context::new().map_err(io::Error::other)?;
            let devices = context.devices().map_err(io::Error::other)?;
            let device = devices
                .iter()
                .find(|device| {
                    device.device_descriptor().is_ok_and(|descriptor| {
                        descriptor.vendor_id() == vid && descriptor.product_id() == pid
                    })
                })
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "USB device not found"))?;
            let configuration = device
                .active_config_descriptor()
                .or_else(|_| device.config_descriptor(0))
                .map_err(io::Error::other)?;
            let packet_size = configuration
                .interfaces()
                .flat_map(|candidate| candidate.descriptors())
                .filter(|descriptor| descriptor.interface_number() == interface)
                .flat_map(|descriptor| descriptor.endpoint_descriptors())
                .find(|endpoint| endpoint.address() == out)
                .map(|endpoint| usize::from(endpoint.max_packet_size()))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "USB bulk OUT endpoint not found")
                })?;
            let handle = device.open().map_err(io::Error::other)?;
            let _ = handle.set_auto_detach_kernel_driver(true);
            handle
                .set_active_configuration(configuration.number())
                .map_err(io::Error::other)?;
            handle
                .claim_interface(interface)
                .map_err(io::Error::other)?;
            handle
                .set_alternate_setting(interface, 0)
                .map_err(io::Error::other)?;
            // Match the Python transport: a status block can outlive the
            // process which requested it, so discard stale replies before a
            // new job. A timeout means the endpoint is clean.
            if let Some(endpoint) = input {
                let mut stale = [0_u8; 64];
                for _ in 0..8 {
                    match handle.read_bulk(endpoint, &mut stale, Duration::from_millis(50)) {
                        Ok(0) | Err(rusb::Error::Timeout) => break,
                        Ok(_) => {}
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
            }
            Ok(Self {
                handle,
                out,
                input,
                payload_limit: payload_limit.max(1).min(packet_size.max(1)),
                timeout: Duration::from_secs(3),
            })
        }
    }
    impl Transport for UsbTransport {
        fn payload_limit(&self) -> usize {
            self.payload_limit
        }
        fn command_limit(&self) -> usize {
            // libusb accepts one logical bulk transfer and packetizes it for
            // the endpoint. The working Python driver relies on this for the
            // 200-byte Brother invalidate command.
            usize::MAX
        }
        fn subscribe_notifications(
            &mut self,
        ) -> TransportFuture<'_, Result<NotificationSupport, TransportError>> {
            Box::pin(async move {
                Ok(if self.input.is_some() {
                    NotificationSupport::Subscribed
                } else {
                    NotificationSupport::Unavailable
                })
            })
        }
        fn write<'a>(
            &'a mut self,
            b: &'a [u8],
            _: WriteKind,
        ) -> TransportFuture<'a, Result<(), TransportError>> {
            Box::pin(async move {
                let written = self
                    .handle
                    .write_bulk(self.out, b, self.timeout)
                    .map_err(transport_error)?;
                if written != b.len() {
                    return Err(transport_error(format!(
                        "short USB bulk write: accepted {written} of {} bytes",
                        b.len()
                    )));
                }
                Ok(())
            })
        }
        fn delay(&mut self, duration: Duration) -> TransportFuture<'_, ()> {
            Box::pin(async move { thread::sleep(duration) })
        }
        fn wait_response(
            &mut self,
            timeout: Duration,
        ) -> TransportFuture<'_, Result<WaitOutcome, TransportError>> {
            Box::pin(async move {
                let Some(endpoint) = self.input else {
                    return Ok(WaitOutcome::Unavailable);
                };
                let deadline = std::time::Instant::now() + timeout;
                let mut b = vec![0; 64];
                loop {
                    let Some(remaining) =
                        deadline.checked_duration_since(std::time::Instant::now())
                    else {
                        return Ok(WaitOutcome::Timeout);
                    };
                    match self.handle.read_bulk(endpoint, &mut b, remaining) {
                        // QL printers can return zero-length USB packets while a
                        // status reply is being prepared; keep polling.
                        Ok(0) => thread::sleep(Duration::from_millis(50)),
                        Ok(n) => {
                            b.truncate(n);
                            return Ok(WaitOutcome::Response(b));
                        }
                        Err(rusb::Error::Timeout) => return Ok(WaitOutcome::Timeout),
                        Err(e) => return Err(transport_error(e)),
                    }
                }
            })
        }
        fn disconnect(&mut self) -> TransportFuture<'_, Result<(), TransportError>> {
            Box::pin(async { Ok(()) })
        }
    }
    pub fn discover(include_all: bool) -> io::Result<Vec<NativeDevice>> {
        let context = rusb::Context::new().map_err(io::Error::other)?;
        let devices = context.devices().map_err(io::Error::other)?;
        let mut out = Vec::new();
        for device in devices.iter() {
            let descriptor = device.device_descriptor().map_err(io::Error::other)?;
            let is_printer = descriptor.class_code() == 7
                || (0..descriptor.num_configurations()).any(|index| {
                    device.config_descriptor(index).is_ok_and(|configuration| {
                        configuration
                            .interfaces()
                            .flat_map(|interface| interface.descriptors())
                            .any(|interface| interface.class_code() == 7)
                    })
                });
            if !include_all && !is_printer {
                continue;
            }
            let handle = device.open().ok();
            let descriptor_name = handle.as_ref().and_then(|handle| {
                handle
                    .read_product_string_ascii(&descriptor)
                    .ok()
                    .or_else(|| handle.read_manufacturer_string_ascii(&descriptor).ok())
            });
            let descriptor_serial = handle
                .as_ref()
                .and_then(|handle| handle.read_serial_number_string_ascii(&descriptor).ok());
            #[cfg(target_os = "linux")]
            let sysfs = linux_sysfs_strings(device.bus_number(), device.address());
            #[cfg(not(target_os = "linux"))]
            let sysfs = (None, None);
            let name = descriptor_name.or(sysfs.0);
            let serial_number = descriptor_serial.or(sysfs.1);
            let ieee1284_device_id = handle.as_ref().and_then(|handle| {
                read_ieee1284_device_id(&device, handle, Duration::from_millis(250))
                    .ok()
                    .flatten()
            });
            out.push(NativeDevice {
                transport: "usb".into(),
                address: format!(
                    "usb-device:{:04x}:{:04x}:{:03}:{:03}",
                    descriptor.vendor_id(),
                    descriptor.product_id(),
                    device.bus_number(),
                    device.address()
                ),
                name,
                usb_printer_class: is_printer,
                probed_model: None,
                vendor_id: Some(descriptor.vendor_id()),
                product_id: Some(descriptor.product_id()),
                serial_number,
                ieee1284_device_id,
                #[cfg(feature = "network")]
                network: None,
            });
        }
        Ok(out)
    }

    /// Ask a USB printer-class endpoint for its Phomemo serial number. This is
    /// vendor-specific and therefore only called for explicit `--probe`
    /// discovery after standard passive identity techniques have failed.
    pub fn probe_phomemo_serial(device: &NativeDevice) -> io::Result<Option<String>> {
        if device.transport != "usb" || !device.usb_printer_class {
            return Ok(None);
        }
        let mut endpoint = device.address.rsplit(':');
        let address = endpoint.next().and_then(|value| value.parse::<u8>().ok());
        let bus = endpoint.next().and_then(|value| value.parse::<u8>().ok());
        let (Some(vendor_id), Some(product_id), Some(bus), Some(address)) =
            (device.vendor_id, device.product_id, bus, address)
        else {
            return Ok(None);
        };
        let identity = mb_printer_native::transports::usb::UsbIdentity {
            vendor_id,
            product_id,
            bus,
            address,
        };
        let candidates =
            mb_printer_native::transports::usb::discover_rusb_bulk().map_err(io::Error::other)?;
        let Some(candidate) =
            mb_printer_native::transports::usb::select_bulk_candidate(&candidates, identity)
                .filter(|candidate| {
                    candidate.interface_class == 7 && candidate.in_endpoint.is_some()
                })
        else {
            return Ok(None);
        };
        let mut target = mb_printer_native::transports::usb::open_rusb_with_limits(
            candidate,
            usize::from(candidate.max_packet_size),
            64 * 1024,
            4 * 1024,
            1_000,
        )
        .map_err(io::Error::other)?;
        super::block_on(phomemo_serial_dialogue(&mut target))
            .map_err(io::Error::other)?
            .map_err(io::Error::other)
    }

    /// Vendor-specific Phomemo serial-number exchange over an open bulk endpoint.
    async fn phomemo_serial_dialogue<T: Transport + ?Sized>(
        target: &mut T,
    ) -> Result<Option<String>, TransportError> {
        target.subscribe_notifications().await?;

        // Ignore stale notifications and query echoes left by another client.
        for _ in 0..4 {
            match target.wait_response(Duration::from_millis(20)).await? {
                WaitOutcome::Response(_) => {}
                WaitOutcome::Timeout | WaitOutcome::Unavailable => break,
            }
        }
        target
            .write(&[0x1f, 0x11, 0x09], WriteKind::Command)
            .await?;
        let deadline = std::time::Instant::now() + Duration::from_millis(800);
        loop {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return Ok(None);
            };
            match target.wait_response(remaining).await? {
                WaitOutcome::Response(frame) if frame.starts_with(&[0x1a, 0x08]) => {
                    return Ok(mb_printer_core::protocol::phomemo_parse_status(&[frame]).serial);
                }
                WaitOutcome::Response(_) => {}
                WaitOutcome::Timeout | WaitOutcome::Unavailable => return Ok(None),
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn linux_sysfs_strings(bus: u8, address: u8) -> (Option<String>, Option<String>) {
        linux_sysfs_strings_at(Path::new("/sys/bus/usb/devices"), bus, address)
    }

    #[cfg(target_os = "linux")]
    fn linux_sysfs_strings_at(
        root: &Path,
        bus: u8,
        address: u8,
    ) -> (Option<String>, Option<String>) {
        let Some(path) = std::fs::read_dir(root).ok().and_then(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| {
                    read_sysfs_number(&path.join("busnum")) == Some(u16::from(bus))
                        && read_sysfs_number(&path.join("devnum")) == Some(u16::from(address))
                })
        }) else {
            return (None, None);
        };
        let read_string = |name: &str| {
            std::fs::read_to_string(path.join(name))
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let product = read_string("product");
        let manufacturer = read_string("manufacturer");
        (
            product
                .or(manufacturer)
                .or_else(|| linux_udev_database_name(&path)),
            read_string("serial"),
        )
    }

    #[cfg(target_os = "linux")]
    fn read_sysfs_number(path: &Path) -> Option<u16> {
        std::fs::read_to_string(path).ok()?.trim().parse().ok()
    }

    #[cfg(target_os = "linux")]
    fn linux_udev_database_name(device: &Path) -> Option<String> {
        let uevent = std::fs::read_to_string(device.join("uevent")).ok()?;
        let number = |key: &str| {
            uevent
                .lines()
                .find_map(|line| line.strip_prefix(key))?
                .parse::<u32>()
                .ok()
        };
        let properties = std::fs::read_to_string(format!(
            "/run/udev/data/c{}:{}",
            number("MAJOR=")?,
            number("MINOR=")?
        ))
        .ok()?;
        udev_database_name(&properties)
    }

    #[cfg(target_os = "linux")]
    fn udev_database_name(properties: &str) -> Option<String> {
        ["E:ID_MODEL_FROM_DATABASE=", "E:ID_VENDOR_FROM_DATABASE="]
            .into_iter()
            .find_map(|prefix| {
                properties
                    .lines()
                    .find_map(|line| line.strip_prefix(prefix))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            })
    }

    fn read_ieee1284_device_id(
        device: &rusb::Device<rusb::Context>,
        handle: &DeviceHandle<rusb::Context>,
        timeout: Duration,
    ) -> io::Result<Option<String>> {
        let config = device
            .active_config_descriptor()
            .map_err(io::Error::other)?;
        let Some(interface) = config
            .interfaces()
            .flat_map(|interface| interface.descriptors())
            .find(|descriptor| descriptor.class_code() == 7)
            .map(|descriptor| descriptor.interface_number())
        else {
            return Ok(None);
        };
        let mut bytes = vec![0_u8; 2048];
        let length = handle
            .read_control(0xa1, 0, 0, u16::from(interface), &mut bytes, timeout)
            .map_err(io::Error::other)?;
        parse_ieee1284_device_id(&bytes[..length]).map(Some)
    }

    pub fn parse_ieee1284_device_id(bytes: &[u8]) -> io::Result<String> {
        if bytes.len() < 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "short IEEE-1284 device ID",
            ));
        }
        let declared = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        if declared < 2 || declared > bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid IEEE-1284 device ID length",
            ));
        }
        let value = std::str::from_utf8(&bytes[2..declared])
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
            .trim_matches(char::from(0))
            .trim()
            .to_owned();
        if value.is_empty() || !value.contains(';') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "malformed IEEE-1284 device ID",
            ));
        }
        Ok(value)
    }

    #[cfg(test)]
    mod tests {
        #[cfg(target_os = "linux")]
        use std::fs;

        #[test]
        fn parses_bounded_ieee1284_identity() {
            let payload = b"MFG:Brother;MDL:QL-1100;CMD:RASTER;";
            let mut bytes = ((payload.len() + 2) as u16).to_be_bytes().to_vec();
            bytes.extend_from_slice(payload);
            assert_eq!(
                super::parse_ieee1284_device_id(&bytes).unwrap(),
                String::from_utf8(payload.to_vec()).unwrap()
            );
            assert!(super::parse_ieee1284_device_id(&[0, 40, b'M']).is_err());
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn reads_usb_names_without_opening_the_device() {
            let root = tempfile::tempdir().unwrap();
            let device = root.path().join("1-4");
            fs::create_dir(&device).unwrap();
            fs::write(device.join("busnum"), "1\n").unwrap();
            fs::write(device.join("devnum"), "60\n").unwrap();
            fs::write(device.join("manufacturer"), "Brother\n").unwrap();
            fs::write(device.join("product"), "QL-1110NWB\n").unwrap();
            fs::write(device.join("serial"), "000A4G930764\n").unwrap();

            assert_eq!(
                super::linux_sysfs_strings_at(root.path(), 1, 60),
                (
                    Some("QL-1110NWB".to_owned()),
                    Some("000A4G930764".to_owned())
                )
            );
            assert_eq!(
                super::linux_sysfs_strings_at(root.path(), 1, 61),
                (None, None)
            );
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn prefers_udev_model_name_then_vendor_name() {
            assert_eq!(
                super::udev_database_name(
                    "E:ID_VENDOR_FROM_DATABASE=Cambridge Silicon Radio, Ltd\n\
                     E:ID_MODEL_FROM_DATABASE=Bluetooth Dongle (HCI mode)\n"
                ),
                Some("Bluetooth Dongle (HCI mode)".to_owned())
            );
            assert_eq!(
                super::udev_database_name("E:ID_VENDOR_FROM_DATABASE=Acme\n"),
                Some("Acme".to_owned())
            );
        }
    }
}

pub struct TcpTransport {
    stream: TcpStream,
    payload_limit: usize,
}
impl TcpTransport {
    pub fn connect(address: &str, payload_limit: usize, timeout: Duration) -> io::Result<Self> {
        let addr = address.to_socket_addrs()?.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "TCP address did not resolve")
        })?;
        let stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            payload_limit,
        })
    }
}
impl Transport for TcpTransport {
    fn payload_limit(&self) -> usize {
        self.payload_limit
    }
    fn subscribe_notifications(
        &mut self,
    ) -> TransportFuture<'_, Result<NotificationSupport, TransportError>> {
        Box::pin(async { Ok(NotificationSupport::Unavailable) })
    }
    fn write<'a>(
        &'a mut self,
        b: &'a [u8],
        _: WriteKind,
    ) -> TransportFuture<'a, Result<(), TransportError>> {
        Box::pin(async move { self.stream.write_all(b).map_err(transport_error) })
    }
    fn delay(&mut self, duration: Duration) -> TransportFuture<'_, ()> {
        Box::pin(async move { thread::sleep(duration) })
    }
    fn wait_response(
        &mut self,
        timeout: Duration,
    ) -> TransportFuture<'_, Result<WaitOutcome, TransportError>> {
        Box::pin(async move {
            self.stream
                .set_read_timeout(Some(timeout))
                .map_err(transport_error)?;
            let mut b = vec![0; 4096];
            match self.stream.read(&mut b) {
                Ok(0) => Ok(WaitOutcome::Unavailable),
                Ok(n) => {
                    b.truncate(n);
                    Ok(WaitOutcome::Response(b))
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    Ok(WaitOutcome::Timeout)
                }
                Err(e) => Err(transport_error(e)),
            }
        })
    }
    fn disconnect(&mut self) -> TransportFuture<'_, Result<(), TransportError>> {
        Box::pin(async move {
            self.stream
                .shutdown(std::net::Shutdown::Both)
                .map_err(transport_error)
        })
    }
}

#[derive(Serialize)]
struct Capture<'a> {
    schema: u8,
    plan: &'a Plan,
    physical_events: &'a [PhysicalEvent],
    concatenated_bytes: Vec<u8>,
}
pub fn save_capture(path: &Path, plan: &Plan, transport: &CaptureTransport) -> io::Result<()> {
    let bytes = transport
        .events
        .iter()
        .filter_map(|e| {
            if let PhysicalEvent::Write { bytes } = e {
                Some(bytes.as_slice())
            } else {
                None
            }
        })
        .flatten()
        .copied()
        .collect();
    let c = Capture {
        schema: 1,
        plan,
        physical_events: &transport.events,
        concatenated_bytes: bytes,
    };
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&c).map_err(io::Error::other)?,
    )
}
pub fn capture_json(plan: &Plan, transport: &CaptureTransport) -> io::Result<Vec<u8>> {
    let bytes = transport
        .events
        .iter()
        .filter_map(|e| {
            if let PhysicalEvent::Write { bytes } = e {
                Some(bytes.as_slice())
            } else {
                None
            }
        })
        .flatten()
        .copied()
        .collect();
    serde_json::to_vec_pretty(&Capture {
        schema: 1,
        plan,
        physical_events: &transport.events,
        concatenated_bytes: bytes,
    })
    .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_printer_core::{
        capabilities,
        protocol::{self, Options, Raster},
    };
    #[tokio::test]
    async fn capture_preserves_physical_chunking_and_bytes() {
        let p = capabilities::by_id("m110").unwrap();
        let plan = protocol::plan(
            &p,
            &Raster {
                width_bytes: 1,
                height: 16,
                data: vec![1; 16],
            },
            &Options::default(),
        )
        .unwrap();
        let mut t = CaptureTransport::new(8);
        let progress = mb_printer_native::execute(&plan, &mut t).await.unwrap();
        assert_eq!(
            progress.bytes_written,
            t.events
                .iter()
                .filter_map(|e| if let PhysicalEvent::Write { bytes } = e {
                    Some(bytes.len() as u64)
                } else {
                    None
                })
                .sum::<u64>()
        );
    }
}
