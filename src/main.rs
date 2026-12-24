// SPDX-License-Identifier: AGPL-3.0-or-later
use clap::Parser;
#[cfg(feature = "snmp")]
use fs2::FileExt as _;
use mb_printer_cli::{
    api::{self, ApiState},
    assets,
    auth::{self, AuthStore},
    cli::{
        AssetCommand, AssetImportCommand, Cli, CloudCommand, Command, ConfigCommand,
        DocumentCommand, EndpointCommand, GrantCommand, PrinterCommand, PrinterSnmpCommand,
        PrinterWifiCommand, ServiceCommand, ServiceWifiCommand, SettingsCommand, TestPattern,
    },
    config, laposte,
    output::{self, CommandOutput, OutputFormat, Warning},
    printer_ops,
    printers::{
        Printer, PrinterEndpoint, PrinterStore, PrinterTransport, SnmpConfig, SnmpPassword,
    },
    raster,
    transport::{
        self, CaptureTransport, PhysicalEvent, SerialTransport, TcpTransport, WriteTransport,
    },
};
use mb_printer_core::{
    capabilities,
    protocol::{self, Options, Plan},
};
use mb_printer_native::WriteKind;
use mb_studio_render::v5::Document;
use serde_json::json;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use tracing::Instrument as _;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let json_errors = matches!(cli.log_format, mb_printer_cli::cli::LogFormat::Json);
    init_tracing(&cli);
    if let Err(error) = run(cli).await {
        if json_errors {
            eprintln!(
                "{}",
                json!({"level":"ERROR","target":"mb_printer_cli","message":error.to_string()})
            );
        } else {
            eprintln!("mb-printer: {error}");
        }
        std::process::exit(1);
    }
}

fn init_tracing(cli: &Cli) {
    let default_level = if cli.quiet {
        "error"
    } else if let Some(level) = cli.log_level {
        level.as_str()
    } else {
        match cli.verbose {
            0 => "warn",
            1 => "debug",
            _ => "trace",
        }
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(format!(
            "mb_printer={default_level},mb_printer_cli={default_level}"
        ))
    });
    match cli.log_format {
        mb_printer_cli::cli::LogFormat::Pretty => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_target(false)
                .with_writer(std::io::stderr)
                .try_init();
        }
        mb_printer_cli::cli::LogFormat::Json => {
            let _ = tracing_subscriber::fmt()
                .json()
                .with_env_filter(filter)
                .with_target(true)
                .with_writer(std::io::stderr)
                .try_init();
        }
    }
}

async fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    let config_path = cli.config.unwrap_or_else(config::default_path);
    let mut cfg = config::load(&config_path)?;
    let catalogue_path = cfg.catalogue_path.clone().unwrap_or_else(|| {
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("catalogues.json")
    });
    cfg.catalogue_path = Some(catalogue_path.clone());
    if cfg.printers_path.is_none() {
        let directory = config_path.parent().unwrap_or_else(|| Path::new("."));
        let printers_path = directory.join("printers.json");
        let previous_path = directory.join("connections.json");
        if !printers_path.exists() && previous_path.exists() {
            let migrated = PrinterStore::load(&previous_path)?;
            migrated.save(&printers_path)?;
            tracing::info!(
                source = %previous_path.display(),
                destination = %printers_path.display(),
                printer_count = migrated.printers.len(),
                "migrated printer store"
            );
        }
        cfg.printers_path = Some(printers_path);
    }
    if cfg.jobs_path.is_none() {
        cfg.jobs_path = Some(
            config_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("jobs.json"),
        );
    }
    let output_format = cli.format;
    match cli.command {
        Command::Document { command } => match command {
            DocumentCommand::Inspect { input } => {
                let data = fs::read_to_string(&input)?;
                let document = load_document(&input)?;
                let errors = document
                    .validate()
                    .err()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|error| error.to_string())
                    .collect::<Vec<_>>();
                let details = json!({"path":input,"bytes":data.len(),"version":document.version,"name":document.name,"media":document.media,"elements":document.elements.len(),"resources":document.resources.len(),"valid":errors.is_empty(),"errors":errors});
                emit_serialized(output_format, &details)?;
            }
            DocumentCommand::Validate { input } => {
                validate_document(&input)?;
                let data = json!({"path": input, "valid": true});
                output::emit(
                    output_format,
                    &CommandOutput::new(&data, "Valid label document.", "valid"),
                )?;
            }
            DocumentCommand::Fields { input } => {
                emit_serialized(output_format, &load_document(&input)?.fields)?;
            }
            DocumentCommand::ImportSvg {
                input,
                output,
                width_mm,
                height_mm,
                dpi,
            } => {
                use base64::Engine as _;
                use sha2::{Digest, Sha256};
                if width_mm <= 0.0 || height_mm <= 0.0 {
                    return Err("SVG media dimensions must be positive".into());
                }
                let svg = fs::read(&input)?;
                let sha = format!("{:x}", Sha256::digest(&svg));
                let width = (width_mm * 1000.0).round() as i64;
                let height = (height_mm * 1000.0).round() as i64;
                let document = json!({"version":4,"name":input.file_stem().and_then(|v|v.to_str()).unwrap_or("Imported SVG"),"media":{"width":width,"height":height,"unit":"micrometre","dpi":dpi,"orientation":"portrait","printableBounds":{"x":0,"y":0,"width":width,"height":height},"shape":"rectangle","continuous":false,"zones":[]},"coordinateSystem":{"unit":"micrometre","origin":"top-left","rounding":"half-away-from-zero"},"elements":[{"type":"svg","id":"imported-svg","transform":{"x":0,"y":0,"width":width,"height":height},"zOrder":0,"resource":"svg-source"}],"resources":[{"id":"svg-source","mediaType":"image/svg+xml","sha256":sha,"dataBase64":base64::engine::general_purpose::STANDARD.encode(svg)}],"fields":[],"extensions":{}});
                let parsed = Document::from_json(&document.to_string())?;
                parsed.validate().map_err(|errors| {
                    errors
                        .into_iter()
                        .map(|error| error.to_string())
                        .collect::<Vec<_>>()
                        .join("; ")
                })?;
                fs::write(&output, serde_json::to_vec_pretty(&document)?)?;
                emit_file(output_format, &output)?;
            }
            DocumentCommand::Render(args) => {
                let document = load_document(&args.input)?;
                let mut image = raster::render(&document, args.dpi)?;
                image = raster::preview_transform(
                    &image,
                    args.zoom,
                    args.offset_x_mm * f64::from(args.dpi) / 25.4,
                    args.offset_y_mm * f64::from(args.dpi) / 25.4,
                )?;
                if let (Some(width), Some(height)) = (args.tile_width, args.tile_height) {
                    for (index, tile) in raster::tiles(&image, width, height)?.iter().enumerate() {
                        let path = args.output.with_extension(format!("{:04}.png", index + 1));
                        raster::save_png(tile, args.dpi, &path)?;
                    }
                } else if args
                    .output
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
                {
                    let bytes = if let Some(paper) = &args.paper {
                        raster::sheet_pdf(
                            &image,
                            document.media.width,
                            document.media.height,
                            args.dpi,
                            paper,
                            args.margin_mm,
                            args.gap_mm,
                            args.columns,
                            args.rows,
                            args.cut_marks,
                        )?
                    } else {
                        raster::pdf(&image, args.dpi)?
                    };
                    fs::write(&args.output, bytes)?;
                } else if args
                    .output
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
                {
                    fs::write(
                        &args.output,
                        raster::svg_document(&document, &image, args.dpi)?,
                    )?;
                } else {
                    raster::save_png(&image, args.dpi, &args.output)?;
                }
                emit_file(output_format, &args.output)?;
            }
            DocumentCommand::Laposte {
                command: mb_printer_cli::cli::LaposteCommand::Print(args),
            } => {
                let mut options = args.options;
                options.result_format = output_format;
                resolve_saved_printer(&mut options, &cfg)?;
                apply_config_defaults(&mut options, &cfg)?;
                laposte::validate_a4(&args.input, &options.page)?;
                let model = options
                    .model
                    .as_deref()
                    .ok_or("printer model is required for La Poste printing")?;
                let printer = capabilities::by_id(model)
                    .ok_or_else(|| format!("unknown printer model {model}"))?;
                let dpi = options.dpi.unwrap_or(printer.dpi);
                let stamps =
                    laposte::extract_pdf(&args.input, args.laposte_format, dpi, &options.page)?;
                let stamps = select_laposte_slots(stamps, &args.slots)?;
                if stamps.is_empty() {
                    return Err("La Poste sheet contains no occupied stamps".into());
                }
                for (index, stamp) in stamps.iter().enumerate() {
                    let plan = plan_stamp(stamp, &printer, &options)?;
                    let mut stamp_options = options.clone();
                    if stamps.len() > 1
                        && let Some(path) = &options.capture
                    {
                        stamp_options.capture =
                            Some(path.with_extension(format!("{}.json", index + 1)));
                    }
                    execute_plan(&plan, &stamp_options).await?;
                }
                emit_message(
                    output_format,
                    "laposte-printed",
                    format!("Processed {} occupied La Poste stamps.", stamps.len()),
                )?;
            }
            DocumentCommand::Laposte {
                command: mb_printer_cli::cli::LaposteCommand::Extract(args),
            } => {
                laposte::validate_a4(&args.input, &args.page)?;
                let stamps =
                    laposte::extract_pdf(&args.input, args.laposte_format, args.dpi, &args.page)?;
                let stamps = select_laposte_slots(stamps, &args.slots)?;
                if stamps.is_empty() {
                    return Err("La Poste selection contains no occupied stamps".into());
                }
                fs::write(&args.output, laposte::export_stamps_pdf(&stamps, args.dpi)?)?;
                let data = json!({"path": args.output, "occupiedStamps": stamps.len()});
                output::emit(
                    output_format,
                    &CommandOutput::new(
                        &data,
                        format!(
                            "Wrote {} ({} occupied stamps)",
                            args.output.display(),
                            stamps.len()
                        ),
                        format!("{}\t{}", args.output.display(), stamps.len()),
                    ),
                )?;
            }
        },
        Command::Model {
            command: mb_printer_cli::cli::ModelCommand::List,
        } => {
            let models = capabilities::bundled();
            let rows = models
                .iter()
                .map(|model| {
                    vec![
                        model.id.clone(),
                        model.name.clone(),
                        format!("{:?}", model.protocol).to_lowercase(),
                        model.dpi.to_string(),
                    ]
                })
                .collect::<Vec<_>>();
            output::emit(
                output_format,
                &CommandOutput::new(
                    &models,
                    output::table(&["ID", "NAME", "PROTOCOL", "DPI"], &rows),
                    output::text_rows(&rows),
                ),
            )?;
        }
        Command::Discover(args) => discover(args, output_format).await?,
        Command::Printer { command } => {
            printer_command(command, &cfg, output_format).await?;
        }
        #[cfg(any())]
        Command::Usb { command } => match command {
            UsbCommand::List { all } => {
                #[cfg(feature = "usb")]
                println!(
                    "{}",
                    serde_json::to_string_pretty(&transport::usb::discover(all)?)?
                );
                #[cfg(not(feature = "usb"))]
                {
                    let _ = all;
                    return Err("USB discovery requires the usb Cargo feature".into());
                }
            }
            UsbCommand::Info { address } => {
                #[cfg(feature = "usb")]
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &transport::usb::discover(true)?
                            .into_iter()
                            .find(|device| device.address == address)
                            .ok_or("USB device not found")?
                    )?
                );
                #[cfg(not(feature = "usb"))]
                {
                    let _ = address;
                    return Err("USB discovery requires the usb Cargo feature".into());
                }
            }
            UsbCommand::Report {
                selector,
                output,
                format,
                unsafe_unredacted,
            } => {
                #[cfg(feature = "usb")]
                {
                    let report = printer_ops::usb_system_report(
                        selector.device.as_deref(),
                        !unsafe_unredacted,
                    )?;
                    let bytes = match format {
                        ReportFormat::Json => serde_json::to_vec_pretty(&report)?,
                        ReportFormat::Text => report.text.into_bytes(),
                    };
                    write_owner_only(&output, &bytes)?;
                    println!("{}", output.display());
                }
                #[cfg(not(feature = "usb"))]
                {
                    let _ = (selector, output, format, unsafe_unredacted);
                    return Err("Brother reports require the usb Cargo feature".into());
                }
            }
        },
        #[cfg(any())]
        Command::Wifi { command } => match command {
            WifiCommand::Scan { input, selector } => {
                if let Some(input) = input {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&printer_ops::parse_wireless_scan(
                            &fs::read(input)?
                        ))?
                    );
                } else {
                    #[cfg(feature = "usb")]
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&printer_ops::usb_wireless_scan(
                            selector.device.as_deref()
                        )?)?
                    );
                    #[cfg(not(feature = "usb"))]
                    {
                        let _ = selector;
                        return Err("live wireless scans require the usb Cargo feature".into());
                    }
                }
            }
            WifiCommand::Status { input, selector } => {
                if let Some(input) = input {
                    let data = fs::read(input)?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&printer_ops::parse_wireless_status(&data))?
                    );
                } else {
                    #[cfg(feature = "usb")]
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&printer_ops::usb_wireless_status(
                            selector.device.as_deref()
                        )?)?
                    );
                    #[cfg(not(feature = "usb"))]
                    {
                        let _ = selector;
                        return Err("live wireless status requires the usb Cargo feature".into());
                    }
                }
            }
            WifiCommand::Encode { ssid, password } => {
                let obfuscated = password.as_deref().map(|value| {
                    mb_printer_cli::device::xor_password(value.as_bytes())
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                });
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"ssid":ssid,"encodedSsid":mb_printer_cli::device::encode_ssid(&ssid),"obfuscatedPasswordHex":obfuscated,"warning":"reversible device obfuscation; treat as a credential"})
                    )?
                );
            }
            WifiCommand::Decode { input } => {
                let data = fs::read(input)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&printer_ops::parse_wireless_status(&data))?
                );
            }
            WifiCommand::Configure {
                ssid,
                password_stdin,
                encryption,
                authentication,
                no_reboot,
                dry_run,
                capture,
                transport,
                baud,
            } => {
                let mut password = String::new();
                if password_stdin {
                    use std::io::Read as _;
                    std::io::stdin().read_to_string(&mut password)?;
                    while password.ends_with(['\n', '\r']) {
                        password.pop();
                    }
                } else if authentication != "open" {
                    return Err(
                        "use --password-stdin so credentials never appear in process arguments"
                            .into(),
                    );
                }
                let command = mb_printer_cli::device::wifi_configure(
                    &ssid,
                    &password,
                    &encryption,
                    &authentication,
                    !no_reboot,
                )?;
                if dry_run {
                    let capture = capture.ok_or("--dry-run requires --capture")?;
                    fs::write(&capture, command)?;
                    println!("{}", capture.display());
                } else {
                    use mb_printer_native::Transport as _;
                    let uri = transport
                        .as_deref()
                        .ok_or("Wi-Fi configuration requires --transport")?;
                    if let Some(path) = uri.strip_prefix("file:") {
                        let mut target = WriteTransport::file(Path::new(path), command.len())?;
                        target.write(&command, WriteKind::Command).await?;
                    } else if let Some(address) = uri.strip_prefix("tcp://") {
                        let mut target =
                            TcpTransport::connect(address, command.len(), Duration::from_secs(5))?;
                        target.write(&command, WriteKind::Command).await?;
                    } else if let Some(path) = uri.strip_prefix("serial:") {
                        let mut target =
                            SerialTransport::open(Path::new(path), baud, command.len())?;
                        target.write(&command, WriteKind::Command).await?;
                    } else if let Some(spec) = uri.strip_prefix("rfcomm:") {
                        #[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
                        {
                            let (address, channel) = parse_rfcomm(spec)?;
                            let mut target =
                                mb_printer_native::transports::rfcomm::RfcommTransport::bind(
                                    0,
                                    address,
                                    channel,
                                    command.len(),
                                )?;
                            target.write(&command, WriteKind::Command).await?;
                        }
                        #[cfg(not(all(feature = "bluetooth-linux", target_os = "linux")))]
                        {
                            let _ = spec;
                            return Err(
                                "RFCOMM requires the bluetooth-linux feature on Linux".into()
                            );
                        }
                    } else {
                        return Err(
                            "Wi-Fi transport must use file:, tcp://, serial:, or rfcomm:".into(),
                        );
                    }
                }
            }
        },
        #[cfg(any())]
        Command::Status(target) => {
            if let Some(response) = &target.response {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&printer_ops::parse_brother_status(&fs::read(
                        response
                    )?)?)?
                );
            } else if target.selector.device.is_some() {
                #[cfg(feature = "usb")]
                println!(
                    "{}",
                    serde_json::to_string_pretty(&printer_ops::usb_brother_status(
                        target.selector.device.as_deref()
                    )?)?
                );
                #[cfg(not(feature = "usb"))]
                return Err("live USB status requires the usb Cargo feature".into());
            } else if let Some(address) = target
                .printer
                .as_deref()
                .and_then(|value| value.strip_prefix("tcp://"))
            {
                let (host, port) = address
                    .rsplit_once(':')
                    .map_or((address, 631), |(host, port)| {
                        (host, port.parse().unwrap_or(631))
                    });
                let attributes =
                    mb_printer_cli::device::ipp_query(host, port, Duration::from_secs(5))?;
                let keyword = attributes
                    .get("media-ready")
                    .or_else(|| attributes.get("media-default"))
                    .and_then(|values| values.first())
                    .and_then(|value| match value {
                        mb_printer_cli::device::IppValue::Text(value) => Some(value.as_str()),
                        _ => None,
                    });
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"target":target.printer,"connected":true,"status":"ipp-response","media":{"keyword":keyword,"sizeMm":keyword.and_then(mb_printer_cli::device::ipp_media_size)},"attributes":attributes})
                    )?
                );
            } else if let Some(path) = target
                .printer
                .as_deref()
                .and_then(|value| value.strip_prefix("serial:"))
            {
                let mut transport = SerialTransport::open(Path::new(path), 115_200, 128)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&query_brother_status(&mut transport).await?)?
                );
            } else if let Some(spec) = target
                .printer
                .as_deref()
                .and_then(|value| value.strip_prefix("rfcomm:"))
            {
                let _ = spec;
                #[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
                {
                    let (address, channel) = parse_rfcomm(spec)?;
                    let mut transport =
                        mb_printer_native::transports::rfcomm::RfcommTransport::bind(
                            0, address, channel, 128,
                        )?;
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&query_brother_status(&mut transport).await?)?
                    );
                }
                #[cfg(not(all(feature = "bluetooth-linux", target_os = "linux")))]
                return Err("RFCOMM requires the bluetooth-linux feature on Linux".into());
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &json!({"target":target.printer,"connected":false,"status":"pass --printer tcp://HOST[:631] for live Brother IPP status"})
                    )?
                );
            }
        }
        Command::Print(args) => {
            let mut options = args.options;
            options.result_format = output_format;
            resolve_saved_printer(&mut options, &cfg)?;
            apply_config_defaults(&mut options, &cfg)?;
            let document = load_print_input(&args.input, &options)?;
            let batch = expand_batch(&document, &options)?;
            for (index, (document, copies)) in batch.into_iter().enumerate() {
                let mut record_options = options.clone();
                record_options.copies = copies;
                if let Some(path) = &options.capture
                    && options.csv.is_some()
                {
                    record_options.capture =
                        Some(path.with_extension(format!("record-{}.json", index + 1)));
                }
                let plan = plan_document(&document, &record_options)?;
                execute_plan(&plan, &record_options).await?;
            }
        }
        #[cfg(any())]
        Command::DensityTest { mut options } => {
            apply_config_defaults(&mut options, &cfg)?;
            let model = options.model.as_deref().ok_or("--model is required")?;
            let printer = capabilities::by_id(model).ok_or("unknown printer model")?;
            let width_bytes = 40u16;
            let strip = mb_printer_core::protocol::Raster {
                width_bytes,
                height: 30,
                data: vec![0xff; usize::from(width_bytes) * 30],
            };
            for density in 1..=8 {
                let plan = protocol::plan(
                    &printer,
                    &strip,
                    &Options {
                        density,
                        copies: 1,
                        ..Options::default()
                    },
                )?;
                let mut density_options = options.clone();
                density_options.density = density;
                if let Some(path) = &options.capture {
                    density_options.capture =
                        Some(path.with_extension(format!("density-{density}.json")));
                }
                execute_plan(&plan, &density_options).await?;
            }
        }
        #[cfg(any())]
        Command::PrintPdf(args) => {
            let mut options = args.options;
            apply_config_defaults(&mut options, &cfg)?;
            laposte::validate_a4(&args.input, &options.page)?;
            let model = options
                .model
                .as_deref()
                .ok_or("--model is required for La Poste printing")?;
            let printer = capabilities::by_id(model)
                .ok_or_else(|| format!("unknown printer model {model}"))?;
            let dpi = options.dpi.unwrap_or(printer.dpi);
            let stamps =
                laposte::extract_pdf(&args.input, args.laposte_format, dpi, &options.page)?;
            let stamps = select_laposte_slots(stamps, &args.slots)?;
            if stamps.is_empty() {
                return Err("La Poste sheet contains no occupied stamps".into());
            }
            for (index, stamp) in stamps.iter().enumerate() {
                let plan = plan_stamp(stamp, &printer, &options)?;
                let mut stamp_options = options.clone();
                if stamps.len() > 1
                    && let Some(path) = &options.capture
                {
                    stamp_options.capture =
                        Some(path.with_extension(format!("{}.json", index + 1)));
                }
                execute_plan(&plan, &stamp_options).await?;
            }
            eprintln!("processed {} occupied La Poste stamps", stamps.len());
        }
        #[cfg(any())]
        Command::ExtractPdf(args) => {
            laposte::validate_a4(&args.input, &args.page)?;
            let stamps =
                laposte::extract_pdf(&args.input, args.laposte_format, args.dpi, &args.page)?;
            let stamps = select_laposte_slots(stamps, &args.slots)?;
            if stamps.is_empty() {
                return Err("La Poste selection contains no occupied stamps".into());
            }
            fs::write(&args.output, laposte::export_stamps_pdf(&stamps, args.dpi)?)?;
            println!(
                "{} ({} occupied stamps)",
                args.output.display(),
                stamps.len()
            );
        }
        Command::Config { command } => match command {
            ConfigCommand::Show => emit_serialized(output_format, &cfg)?,
            ConfigCommand::Path => {
                let display = config_path.display().to_string();
                let data = json!({"path": config_path});
                output::emit(
                    output_format,
                    &CommandOutput::new(&data, &display, &display),
                )?;
            }
            ConfigCommand::Get { key } => {
                let value = serde_json::to_value(&cfg)?;
                let nested = key
                    .split('.')
                    .try_fold(&value, |current, part| current.get(part));
                emit_serialized(output_format, nested.ok_or("unknown configuration key")?)?;
            }
            ConfigCommand::Set { key, value } => {
                match key.as_str() {
                    "api_port" => cfg.api_port = value.parse()?,
                    "enable_brother_wifi_configuration" => {
                        cfg.enable_brother_wifi_configuration = value.parse()?
                    }
                    "enable_brother_wifi_configuration_pairing" => {
                        cfg.enable_brother_wifi_configuration_pairing = value.parse()?
                    }
                    "max_request_bytes" => cfg.max_request_bytes = value.parse()?,
                    "max_document_bytes" => cfg.max_document_bytes = value.parse()?,
                    "max_recent_jobs" => cfg.max_recent_jobs = value.parse()?,
                    "catalogue_path" => cfg.catalogue_path = Some(value.into()),
                    "printers_path" => cfg.printers_path = Some(value.into()),
                    "jobs_path" => cfg.jobs_path = Some(value.into()),
                    key if key.starts_with("printer_defaults.") => {
                        cfg.printer_defaults
                            .set_text(key.trim_start_matches("printer_defaults."), &value)?;
                    }
                    "allowed_origins" => {
                        cfg.allowed_origins = value
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .collect()
                    }
                    _ => return Err(format!("unknown configuration key {key}").into()),
                };
                config::save(&config_path, &cfg)?;
                emit_message(output_format, "config-set", format!("Set {key}."))?;
            }
            ConfigCommand::Unset { key } => {
                let defaults = config::Config::default();
                match key.as_str() {
                    "api_port" => cfg.api_port = defaults.api_port,
                    "enable_brother_wifi_configuration" => {
                        cfg.enable_brother_wifi_configuration = false
                    }
                    "enable_brother_wifi_configuration_pairing" => {
                        cfg.enable_brother_wifi_configuration_pairing = false
                    }
                    "allowed_origins" => cfg.allowed_origins.clear(),
                    "max_request_bytes" => cfg.max_request_bytes = defaults.max_request_bytes,
                    "max_document_bytes" => cfg.max_document_bytes = defaults.max_document_bytes,
                    "max_recent_jobs" => cfg.max_recent_jobs = defaults.max_recent_jobs,
                    "catalogue_path" => cfg.catalogue_path = None,
                    "printers_path" => cfg.printers_path = None,
                    "jobs_path" => cfg.jobs_path = None,
                    key if key.starts_with("printer_defaults.") => {
                        cfg.printer_defaults
                            .unset(key.trim_start_matches("printer_defaults."))?;
                    }
                    _ => return Err(format!("unknown configuration key {key}").into()),
                }
                config::save(&config_path, &cfg)?;
                emit_message(output_format, "config-unset", format!("Unset {key}."))?;
            }
            ConfigCommand::Migrate { input } => {
                let legacy: serde_json::Value = serde_json::from_slice(&fs::read(input)?)?;
                if let Some(port) = legacy.get("api_port").and_then(serde_json::Value::as_u64) {
                    cfg.api_port = u16::try_from(port)?;
                }
                if let Some(origins) = legacy
                    .get("allowed_origins")
                    .and_then(serde_json::Value::as_array)
                {
                    cfg.allowed_origins = origins
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                let mut migrated = serde_json::Map::new();
                for key in [
                    "model",
                    "transport",
                    "address",
                    "device",
                    "density",
                    "feed",
                    "speed",
                    "offset_x",
                    "offset_y",
                    "align",
                    "dither",
                    "continuous",
                    "gap_mm",
                    "tspl_offset_mm",
                ] {
                    if let Some(value) = legacy.get(key) {
                        migrated.insert(key.into(), value.clone());
                    }
                }
                if let Some(data) = legacy.get("data").and_then(serde_json::Value::as_object) {
                    migrated.insert("data".into(), serde_json::Value::Object(data.clone()));
                }
                cfg.printer_defaults = serde_json::from_value(serde_json::Value::Object(migrated))?;
                config::save(&config_path, &cfg)?;
                emit_message(
                    output_format,
                    "config-migrated",
                    format!(
                        "Migrated supported security/service settings to {}.",
                        config_path.display()
                    ),
                )?;
            }
        },
        Command::Asset { command } => match command {
            AssetCommand::List => {
                emit_serialized(output_format, &assets::load_catalogue(&catalogue_path)?)?
            }
            AssetCommand::Import {
                command: AssetImportCommand::Apk { paths, output },
            } => {
                let bundle = assets::scan_apks(&paths)?;
                let output = output.unwrap_or_else(|| "private.mb-assets".into());
                assets::save_bundle(&output, &bundle)?;
                assets::register_catalogue(&catalogue_path, &output, &bundle)?;
                emit_file(output_format, &output)?;
            }
            AssetCommand::Import {
                command: AssetImportCommand::Android { package, output },
            } => {
                let bundle = assets::import_android(&package)?;
                let output = output.unwrap_or_else(|| "private-android.mb-assets".into());
                assets::save_bundle(&output, &bundle)?;
                assets::register_catalogue(&catalogue_path, &output, &bundle)?;
                emit_file(output_format, &output)?;
            }
        },
        Command::Service { command } => {
            let store_path = auth::store_path(&config_path);
            match command {
                ServiceCommand::Pair { expires_seconds } => {
                    let mut store = AuthStore::load(store_path)?;
                    let pair = store.begin_pairing(Duration::from_secs(expires_seconds))?;
                    let data = json!({"secret": pair.value, "expiresAt": pair.expires_at});
                    output::emit(
                        output_format,
                        &CommandOutput::new(
                            &data,
                            format!(
                                "Pairing secret (expires at {}): {}",
                                pair.expires_at, pair.value
                            ),
                            pair.value,
                        ),
                    )?;
                }
                ServiceCommand::PairAdmin { expires_seconds } => {
                    if !cfg.enable_brother_wifi_configuration_pairing {
                        return Err(
                            "Brother Wi-Fi administrator pairing is disabled; set enable_brother_wifi_configuration_pairing to true locally first"
                                .into(),
                        );
                    }
                    let mut store = AuthStore::load(store_path)?;
                    let pair = store.begin_admin_pairing(Duration::from_secs(expires_seconds))?;
                    let data = json!({"secret": pair.value, "expiresAt": pair.expires_at, "administrator": true});
                    output::emit(
                        output_format,
                        &CommandOutput::new(
                            &data,
                            format!(
                                "Administrator pairing secret (expires at {}): {}",
                                pair.expires_at, pair.value
                            ),
                            pair.value,
                        ),
                    )?;
                }
                ServiceCommand::Grant {
                    command: GrantCommand::List,
                } => emit_serialized(output_format, &AuthStore::load(store_path)?.grants())?,
                ServiceCommand::Grant {
                    command: GrantCommand::Revoke { id },
                } => {
                    let mut store = AuthStore::load(store_path)?;
                    if !store.revoke(id.parse()?)? {
                        return Err("grant not found".into());
                    }
                    emit_message(output_format, "grant-revoked", "Grant revoked.")?;
                }
                ServiceCommand::Grant {
                    command:
                        GrantCommand::Rotate {
                            id,
                            expires_seconds,
                        },
                } => {
                    let mut store = AuthStore::load(store_path)?;
                    let token = store
                        .rotate(id.parse()?, Duration::from_secs(expires_seconds))?
                        .ok_or("grant not found")?;
                    let data = json!({"token": token, "shownOnce": true});
                    output::emit(
                        output_format,
                        &CommandOutput::new(
                            &data,
                            format!("Replacement bearer token (shown once): {token}"),
                            token,
                        ),
                    )?;
                }
                ServiceCommand::Wifi {
                    command: ServiceWifiCommand::Approve { id, yes },
                } => {
                    if !cfg.enable_brother_wifi_configuration {
                        return Err(
                            "Brother Wi-Fi administration is disabled; set enable_brother_wifi_configuration to true locally first"
                                .into(),
                        );
                    }
                    let id = id.parse()?;
                    let mut store = AuthStore::load(store_path)?;
                    let approval = store
                        .wifi_approval(id)
                        .ok_or("Wi-Fi approval not found or already expired")?;
                    if !yes {
                        use std::io::{IsTerminal as _, Write as _};
                        if !std::io::stdin().is_terminal() {
                            return Err(
                                "use --yes when approving from a non-interactive terminal".into()
                            );
                        }
                        eprintln!(
                            "Approve pending Wi-Fi configuration request {} (expires at {})? [y/N]",
                            approval.id, approval.expires_at
                        );
                        std::io::stderr().flush()?;
                        let mut answer = String::new();
                        std::io::stdin().read_line(&mut answer)?;
                        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                            return Err("Wi-Fi approval was not confirmed".into());
                        }
                    }
                    if !store.approve_wifi_approval(id)? {
                        return Err("Wi-Fi approval not found, expired, or already consumed".into());
                    }
                    emit_message(
                        output_format,
                        "wifi-approved",
                        "Wi-Fi configuration request approved; return to the browser to apply it.",
                    )?;
                }
                ServiceCommand::Run { bind, port } => {
                    if cfg.allowed_origins.is_empty() {
                        return Err("configure allowed_origins before serving the API".into());
                    }
                    let state = ApiState::new(AuthStore::load(store_path)?, cfg);
                    if let Some(bind) = bind {
                        api::serve(bind, port, state).await?;
                    } else {
                        api::serve_dual(port, state).await?;
                    }
                }
            }
        }
        Command::Cloud { command } => match command {
            CloudCommand::Enroll { server } => {
                use std::io::BufRead as _;
                eprint!("enrollment code: ");
                let mut code = String::new();
                std::io::stdin().lock().read_line(&mut code)?;
                let code = code.trim();
                if code.is_empty() {
                    return Err("enrollment code is required".into());
                }
                let enrollment = mb_printer_cli::cloud::agent::enroll(&server, code).await?;
                let directory = config_path.parent().unwrap_or_else(|| Path::new("."));
                let token_path = directory.join("cloud-token");
                let jobs_path = directory.join("cloud-jobs.json");
                mb_printer_cli::cloud::agent::save_token(&token_path, &enrollment.token)?;
                cfg.cloud = Some(config::CloudConfig {
                    server: enrollment.agent_url,
                    agent_id: enrollment.agent_id,
                    token_path,
                    jobs_path,
                    printers: Vec::new(),
                });
                config::save(&config_path, &cfg)?;
                emit_message(
                    output_format,
                    "cloud-enrolled",
                    format!("Enrolled cloud agent {}.", enrollment.agent_id),
                )?;
            }
            CloudCommand::Publish { printer, name } => {
                if name.trim().is_empty() || name.len() > 120 {
                    return Err("cloud printer name must contain 1 to 120 characters".into());
                }
                let path = cfg
                    .printers_path
                    .as_ref()
                    .ok_or("printers_path is not configured")?;
                let printers = PrinterStore::load(path)?;
                let saved = printers.find(&printer).ok_or("saved printer not found")?;
                if capabilities::by_id(&saved.model).is_none() {
                    return Err("saved printer has an unknown model".into());
                }
                let connection = saved.id.clone();
                let model = saved.model.clone();
                let cloud = cfg.cloud.as_mut().ok_or("cloud agent is not enrolled")?;
                if cloud
                    .printers
                    .iter()
                    .any(|printer| printer.connection_id == connection)
                {
                    return Err("saved connection is already published".into());
                }
                let printer = config::CloudPrinter {
                    id: uuid::Uuid::new_v4(),
                    connection_id: connection,
                    name: name.trim().to_owned(),
                    model,
                    enabled: true,
                };
                let id = printer.id;
                cloud.printers.push(printer);
                config::save(&config_path, &cfg)?;
                let data = json!({"printerId": id});
                output::emit(
                    output_format,
                    &CommandOutput::new(&data, format!("Published printer {id}."), id.to_string()),
                )?;
            }
            CloudCommand::Unpublish { printer_id } => {
                let cloud = cfg.cloud.as_mut().ok_or("cloud agent is not enrolled")?;
                let original = cloud.printers.len();
                cloud.printers.retain(|printer| printer.id != printer_id);
                if cloud.printers.len() == original {
                    return Err("published printer not found".into());
                }
                config::save(&config_path, &cfg)?;
                emit_message(
                    output_format,
                    "cloud-printer-unpublished",
                    format!("Unpublished printer {printer_id}."),
                )?;
            }
            CloudCommand::Status => {
                let cloud = cfg.cloud.as_ref().ok_or("cloud agent is not enrolled")?;
                emit_serialized(
                    output_format,
                    &json!({
                        "server":cloud.server,
                        "agentId":cloud.agent_id,
                        "tokenConfigured":cloud.token_path.is_file(),
                        "printers":cloud.printers,
                    }),
                )?;
            }
            CloudCommand::Connect => {
                let cloud = cfg.cloud.clone().ok_or("cloud agent is not enrolled")?;
                let mut executor_config = cfg.clone();
                executor_config.jobs_path = None;
                let state = ApiState::new(
                    AuthStore::load(auth::store_path(&config_path))?,
                    executor_config,
                );
                mb_printer_cli::cloud::agent::run(cloud, state, cfg.max_document_bytes).await?;
            }
        },
    }
    Ok(())
}

fn emit_serialized<T: serde::Serialize>(
    format: OutputFormat,
    data: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let pretty = serde_json::to_string_pretty(data)?;
    let text = serde_json::to_string(data)?;
    output::emit(format, &CommandOutput::new(data, pretty, text))?;
    Ok(())
}

fn emit_message(
    format: OutputFormat,
    code: &str,
    message: impl Into<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let message = message.into();
    let data = json!({"code": code, "message": message});
    output::emit(format, &CommandOutput::new(&data, &message, &message))?;
    Ok(())
}

fn emit_file(format: OutputFormat, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let display = path.display().to_string();
    let data = json!({"path": path});
    output::emit(format, &CommandOutput::new(&data, &display, &display))?;
    Ok(())
}

async fn collect_discovery(
    args: &mb_printer_cli::cli::DiscoverArgs,
) -> (
    Vec<mb_printer_cli::discovery::DiscoveryCandidate>,
    Vec<Warning>,
) {
    let report = mb_printer_cli::discovery::discover(mb_printer_cli::discovery::DiscoveryOptions {
        via: args.via.clone(),
        timeout: args.timeout,
        probe: args.probe,
        include_unknown: args.include_unknown,
        max_services: args.max_services,
    })
    .await;
    (report.candidates, report.warnings)
}

async fn discover(
    args: mb_printer_cli::cli::DiscoverArgs,
    format: OutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let (candidates, warnings) = collect_discovery(&args).await;
    if args.strict && !warnings.is_empty() {
        return Err(format!(
            "strict discovery failed: {}",
            warnings
                .iter()
                .map(|warning| warning.message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )
        .into());
    }
    let rows = candidates
        .iter()
        .map(|candidate| {
            vec![
                candidate
                    .name
                    .clone()
                    .unwrap_or_else(|| "Unknown printer".into()),
                candidate.model.clone().unwrap_or_else(|| "unknown".into()),
                candidate.transport.clone(),
                candidate.addresses.join(", "),
                candidate.endpoint.clone(),
            ]
        })
        .collect::<Vec<_>>();
    output::emit(
        format,
        &CommandOutput::new(
            &candidates,
            output::table(&["NAME", "MODEL", "VIA", "ADDRESSES", "ENDPOINT"], &rows),
            output::text_rows(&rows),
        )
        .warnings(warnings),
    )?;
    Ok(())
}

fn printer_store_path(config: &config::Config) -> Result<&Path, Box<dyn std::error::Error>> {
    config
        .printers_path
        .as_deref()
        .ok_or_else(|| "printer store path is not configured".into())
}

fn endpoint_selector<'a>(printer: &'a Printer, selector: &str) -> Option<&'a PrinterEndpoint> {
    printer.endpoints.iter().find(|endpoint| {
        endpoint.id == selector || endpoint.transport.uri().eq_ignore_ascii_case(selector)
    })
}

fn usb_selector(printer: &Printer) -> Result<&str, Box<dyn std::error::Error>> {
    printer
        .endpoints
        .iter()
        .find_map(|endpoint| match &endpoint.transport {
            PrinterTransport::Usb {
                device: Some(device),
                ..
            } => Some(device.as_str()),
            _ => None,
        })
        .ok_or_else(|| {
            format!(
                "printer {} has no USB administration endpoint",
                printer.name
            )
            .into()
        })
}

fn emit_printer(
    printer: &Printer,
    format: OutputFormat,
    action: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let endpoints = printer
        .endpoints
        .iter()
        .map(|endpoint| endpoint.transport.uri())
        .collect::<Vec<_>>()
        .join(", ");
    let redacted = printer.redacted_value();
    output::emit(
        format,
        &CommandOutput::new(
            &redacted,
            format!(
                "{action} printer {}\nModel: {}\nEndpoint: {endpoints}",
                printer.name, printer.model
            ),
            format!("{}\t{}\t{}", printer.name, printer.model, endpoints),
        ),
    )?;
    Ok(())
}

async fn interactive_printer(name: String) -> Result<Printer, Box<dyn std::error::Error>> {
    use std::io::{IsTerminal as _, Write as _};
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err("non-interactive printer setup requires --model MODEL --endpoint URI".into());
    }
    let args = mb_printer_cli::cli::DiscoverArgs {
        via: Vec::new(),
        timeout: Duration::from_secs(3),
        probe: false,
        include_unknown: false,
        strict: false,
        max_services: 64,
    };
    let (candidates, warnings) = collect_discovery(&args).await;
    for warning in warnings {
        eprintln!("warning [{}]: {}", warning.code, warning.message);
    }
    if candidates.is_empty() {
        return Err(
            "no printers were discovered; use --model and --endpoint for manual setup".into(),
        );
    }
    eprintln!("Select a printer:");
    for (index, candidate) in candidates.iter().enumerate() {
        eprintln!(
            "  {}) {} [{}] {}",
            index + 1,
            candidate.name.as_deref().unwrap_or("Unknown printer"),
            candidate.model.as_deref().unwrap_or("unknown model"),
            candidate.endpoint
        );
    }
    eprint!("Printer [1-{}]: ", candidates.len());
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    let index = answer
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|value| (1..=candidates.len()).contains(value))
        .ok_or("invalid printer selection")?
        - 1;
    let selected = &candidates[index];
    let model = if let Some(model) = &selected.model {
        model.clone()
    } else {
        eprint!("Printer model ID: ");
        std::io::stderr().flush()?;
        let mut model = String::new();
        std::io::stdin().read_line(&mut model)?;
        model.trim().to_owned()
    };
    if capabilities::by_id(&model).is_none() {
        return Err(format!("unknown printer model {model}; run `mb-printer model list`").into());
    }
    Ok(Printer::new(
        name,
        model,
        vec![PrinterTransport::parse(&selected.endpoint)?],
    ))
}

async fn printer_command(
    command: PrinterCommand,
    config: &config::Config,
    format: OutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = printer_store_path(config)?;
    let mut store = PrinterStore::load(path)?;
    match command {
        PrinterCommand::List => {
            let redacted = store
                .printers
                .iter()
                .map(Printer::redacted_value)
                .collect::<Vec<_>>();
            let rows = store
                .printers
                .iter()
                .map(|printer| {
                    vec![
                        printer.name.clone(),
                        printer.model.clone(),
                        printer
                            .preferred_endpoint()
                            .map(|endpoint| endpoint.transport.uri())
                            .unwrap_or_else(|_| "-".into()),
                        if store.default_printer.as_deref().is_some_and(|default| {
                            default == printer.id || default.eq_ignore_ascii_case(&printer.name)
                        }) {
                            "yes".into()
                        } else {
                            "".into()
                        },
                    ]
                })
                .collect::<Vec<_>>();
            output::emit(
                format,
                &CommandOutput::new(
                    &redacted,
                    output::table(&["NAME", "MODEL", "ENDPOINT", "DEFAULT"], &rows),
                    output::text_rows(&rows),
                ),
            )?;
        }
        PrinterCommand::Add {
            name,
            model,
            endpoint,
            preferred,
        } => {
            let printer = if endpoint.is_empty() {
                interactive_printer(name).await?
            } else {
                let model = model.ok_or("--model is required with --endpoint")?;
                if capabilities::by_id(&model).is_none() {
                    return Err(format!("unknown printer model {model}").into());
                }
                if endpoint.len() > 1 && preferred.is_none() {
                    return Err("--preferred URI is required with multiple endpoints".into());
                }
                let transports = endpoint
                    .iter()
                    .map(|endpoint| PrinterTransport::parse(endpoint))
                    .collect::<Result<Vec<_>, _>>()?;
                let mut printer = Printer::new(name, model, transports);
                if let Some(preferred) = preferred {
                    let mut matched = false;
                    for endpoint in &mut printer.endpoints {
                        endpoint.preferred = endpoint.transport.uri() == preferred;
                        matched |= endpoint.preferred;
                    }
                    if !matched {
                        return Err("--preferred must match one of the supplied endpoints".into());
                    }
                }
                printer
            };
            store.add(printer.clone())?;
            store.save(path)?;
            emit_printer(&printer, format, "Added")?;
        }
        PrinterCommand::Show { printer } => {
            let printer = store
                .find(&printer)
                .ok_or_else(|| format!("printer {printer} was not found"))?;
            emit_printer(printer, format, "Saved")?;
        }
        PrinterCommand::Rename { printer, new_name } => {
            mb_printer_cli::printers::validate_name(&new_name)?;
            if store.find(&new_name).is_some() {
                return Err(format!("printer {new_name} already exists").into());
            }
            let printer = store
                .find_mut(&printer)
                .ok_or_else(|| format!("printer {printer} was not found"))?;
            printer.name = new_name;
            let printer = printer.clone();
            store.save(path)?;
            emit_printer(&printer, format, "Renamed")?;
        }
        PrinterCommand::Remove { printer } => {
            let removed = store.remove(&printer)?;
            store.save(path)?;
            emit_printer(&removed, format, "Removed")?;
        }
        PrinterCommand::Default { printer, clear } => {
            if clear {
                store.default_printer = None;
            } else if let Some(selector) = printer {
                store.default_printer = Some(
                    store
                        .find(&selector)
                        .ok_or_else(|| format!("printer {selector} was not found"))?
                        .id
                        .clone(),
                );
            } else if let Some(default) = &store.default_printer {
                let printer = store
                    .find(default)
                    .ok_or("configured default printer was not found")?;
                emit_printer(printer, format, "Default")?;
                return Ok(());
            } else {
                output::emit(
                    format,
                    &CommandOutput::new(
                        serde_json::json!({"defaultPrinter": null}),
                        "No default printer is configured.",
                        "",
                    ),
                )?;
                return Ok(());
            }
            store.save(path)?;
            let data = serde_json::json!({"defaultPrinter": store.default_printer});
            output::emit(
                format,
                &CommandOutput::new(&data, "Default printer updated.", "updated"),
            )?;
        }
        PrinterCommand::Endpoint { command } => match command {
            EndpointCommand::List { printer } => {
                let printer = store
                    .find(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                let rows = printer
                    .endpoints
                    .iter()
                    .map(|endpoint| {
                        vec![
                            endpoint.id.clone(),
                            endpoint.transport.kind().into(),
                            endpoint.transport.uri(),
                            if endpoint.preferred { "yes" } else { "" }.into(),
                        ]
                    })
                    .collect::<Vec<_>>();
                output::emit(
                    format,
                    &CommandOutput::new(
                        &printer.endpoints,
                        output::table(&["ID", "VIA", "ENDPOINT", "PREFERRED"], &rows),
                        output::text_rows(&rows),
                    ),
                )?;
            }
            EndpointCommand::Add {
                printer,
                endpoint,
                preferred,
            } => {
                let printer = store
                    .find_mut(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                let transport = PrinterTransport::parse(&endpoint)?;
                if printer
                    .endpoints
                    .iter()
                    .any(|saved| saved.transport.uri() == transport.uri())
                {
                    return Err("endpoint is already configured".into());
                }
                if preferred {
                    for saved in &mut printer.endpoints {
                        saved.preferred = false;
                    }
                }
                printer.endpoints.push(PrinterEndpoint {
                    id: uuid::Uuid::new_v4().to_string(),
                    preferred,
                    transport,
                });
                if printer.endpoints.len() > 1
                    && !printer.endpoints.iter().any(|endpoint| endpoint.preferred)
                {
                    return Err("use --preferred when adding a second endpoint".into());
                }
                let printer = printer.clone();
                store.save(path)?;
                emit_printer(&printer, format, "Updated")?;
            }
            EndpointCommand::Remove { printer, endpoint } => {
                let printer = store
                    .find_mut(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                let index = printer
                    .endpoints
                    .iter()
                    .position(|saved| saved.id == endpoint || saved.transport.uri() == endpoint)
                    .ok_or("endpoint was not found")?;
                if printer.endpoints.len() == 1 {
                    return Err("a saved printer must retain at least one endpoint".into());
                }
                let was_preferred = printer.endpoints.remove(index).preferred;
                if was_preferred {
                    printer.endpoints[0].preferred = true;
                }
                let printer = printer.clone();
                store.save(path)?;
                emit_printer(&printer, format, "Updated")?;
            }
            EndpointCommand::Prefer { printer, endpoint } => {
                let printer = store
                    .find_mut(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                if endpoint_selector(printer, &endpoint).is_none() {
                    return Err("endpoint was not found".into());
                }
                for saved in &mut printer.endpoints {
                    saved.preferred = saved.id == endpoint || saved.transport.uri() == endpoint;
                }
                let printer = printer.clone();
                store.save(path)?;
                emit_printer(&printer, format, "Updated")?;
            }
        },
        PrinterCommand::Settings { command } => match command {
            SettingsCommand::Show { printer } => {
                let printer = store
                    .find(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                emit_serialized(format, &printer.settings)?;
            }
            SettingsCommand::Set {
                printer,
                key,
                value,
            } => {
                let printer = store
                    .find_mut(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                printer.settings.set_text(&key, &value)?;
                let settings = printer.settings.clone();
                store.save(path)?;
                emit_serialized(format, &settings)?;
            }
            SettingsCommand::Unset { printer, key } => {
                let printer = store
                    .find_mut(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                printer.settings.unset(&key)?;
                let settings = printer.settings.clone();
                store.save(path)?;
                emit_serialized(format, &settings)?;
            }
        },
        PrinterCommand::Status(target) => {
            if let Some(response) = target.response {
                let status = printer_ops::parse_brother_status(&fs::read(response)?)?;
                emit_serialized(format, &status)?;
            } else {
                let printer = store.resolve(target.printer.as_deref())?;
                let status = printer_status(printer).await?;
                emit_serialized(format, &status)?;
            }
        }
        PrinterCommand::Test {
            target,
            pattern: TestPattern::Density,
            model,
            dry_run,
            capture,
            transport,
            payload_limit,
            baud,
        } => {
            let mut options = mb_printer_cli::cli::PrintOptions {
                model,
                dry_run,
                capture,
                transport,
                payload_limit,
                baud,
                ..Default::default()
            };
            options.result_format = format;
            if target.is_some() {
                options.printer = target;
            }
            resolve_saved_printer(&mut options, config)?;
            apply_config_defaults(&mut options, config)?;
            density_test(&options).await?;
        }
        PrinterCommand::Report {
            printer,
            output,
            report_format,
            unsafe_unredacted,
        } => {
            let printer = store.resolve(printer.as_deref())?;
            let selector = usb_selector(printer)?;
            #[cfg(feature = "usb")]
            {
                let report = printer_ops::usb_system_report(Some(selector), !unsafe_unredacted)?;
                let bytes = match report_format {
                    mb_printer_cli::cli::ReportFormat::Json => serde_json::to_vec_pretty(&report)?,
                    mb_printer_cli::cli::ReportFormat::Text => report.text.into_bytes(),
                };
                write_owner_only(&output, &bytes)?;
                output::emit(
                    format,
                    &CommandOutput::new(
                        serde_json::json!({"path": output}),
                        format!("Wrote {}", output.display()),
                        output.display().to_string(),
                    ),
                )?;
            }
            #[cfg(not(feature = "usb"))]
            {
                let _ = (selector, output, report_format, unsafe_unredacted);
                return Err("Brother reports require the usb Cargo feature".into());
            }
        }
        PrinterCommand::Wifi { command } => {
            printer_wifi(command, &store, format).await?;
        }
        PrinterCommand::Snmp { command } => {
            printer_snmp(command, &mut store, path, format).await?;
        }
    }
    Ok(())
}

async fn printer_snmp(
    command: PrinterSnmpCommand,
    store: &mut PrinterStore,
    path: &Path,
    format: OutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        PrinterSnmpCommand::Configure {
            printer,
            endpoint,
            password_stdin,
            manufacturer,
            firmware,
            qualification_id,
            endpoint_generation,
        } => {
            endpoint.parse::<std::net::SocketAddr>().map_err(
                |_| "--endpoint must be an IP address and port, for example 192.0.2.10:161",
            )?;
            if !password_stdin {
                return Err(
                    "use --password-stdin so the SNMP password never appears in process arguments"
                        .into(),
                );
            }
            let mut password = String::new();
            use std::io::Read as _;
            std::io::stdin().read_to_string(&mut password)?;
            while password.ends_with(['\n', '\r']) {
                password.pop();
            }
            let password = SnmpPassword::new(password)?;
            let printer = store
                .find_mut(&printer)
                .ok_or_else(|| format!("printer {printer} was not found"))?;
            printer.snmp = Some(SnmpConfig {
                endpoint,
                password,
                manufacturer,
                firmware,
                qualification_id,
                endpoint_generation,
            });
            let printer = printer.clone();
            store.save(path)?;
            emit_printer(&printer, format, "Configured SNMP for")?;
        }
        PrinterSnmpCommand::Inspect { printer } => {
            #[cfg(feature = "snmp")]
            {
                let printer = store
                    .find(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                let (client, qualified) = qualified_snmp_printer(printer)?;
                let inventory = client.inspect_firmware(&qualified).await?;
                emit_serialized(format, &inventory)?;
            }
            #[cfg(not(feature = "snmp"))]
            {
                let _ = (printer, store, format);
                return Err("SNMP inspection requires the snmp Cargo feature".into());
            }
        }
        PrinterSnmpCommand::Set {
            printer,
            property,
            value,
        } => {
            #[cfg(feature = "snmp")]
            {
                let _operation_lock = snmp_operation_lock(path)?;
                let printer = store
                    .find(&printer)
                    .ok_or_else(|| format!("printer {printer} was not found"))?;
                if printer
                    .snmp
                    .as_ref()
                    .is_none_or(|config| config.firmware.is_none())
                {
                    return Err(
                        "SNMP writes require an exact --firmware binding in `printer snmp configure`"
                            .into(),
                    );
                }
                let (client, qualified) = qualified_snmp_printer(printer)?;
                let property = mb_printer_core::snmp::ObjectKey::new(property)?;
                let outcome = client
                    .set_property(
                        &qualified,
                        &property,
                        mb_printer_core::snmp::SetValue::Text(value),
                    )
                    .await?;
                emit_serialized(format, &outcome)?;
            }
            #[cfg(not(feature = "snmp"))]
            {
                let _ = (printer, property, value, store, format);
                return Err("SNMP writes require the snmp Cargo feature".into());
            }
        }
    }
    Ok(())
}

#[cfg(feature = "snmp")]
fn snmp_operation_lock(path: &Path) -> Result<fs::File, Box<dyn std::error::Error>> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("snmp.lock"))?;
    lock.try_lock_exclusive()
        .map_err(|_| "another SNMP write is already in progress")?;
    Ok(lock)
}

#[cfg(feature = "snmp")]
fn qualified_snmp_printer(
    printer: &Printer,
) -> Result<
    (
        mb_printer_native::snmp_properties::PrinterClient,
        mb_printer_native::snmp_properties::QualifiedPrinter,
    ),
    Box<dyn std::error::Error>,
> {
    use mb_printer_core::snmp::DeviceQualification;
    use mb_printer_native::transports::snmp::{ClientLimits, Community, Credentials};

    let config = printer
        .snmp
        .as_ref()
        .ok_or_else(|| format!("printer {} has no SNMP configuration", printer.name))?;
    let qualification = DeviceQualification {
        manufacturer: config.manufacturer.clone(),
        models: vec![printer.model.clone()],
        firmware: config.firmware.clone(),
        qualification_id: config.qualification_id.clone(),
    };
    let client = mb_printer_native::snmp_properties::PrinterClient::brother_mfp(
        qualification.clone(),
        ClientLimits::default(),
    )?;
    let community = Community::new(config.password.expose().as_bytes().to_vec())?;
    let qualified = mb_printer_native::snmp_properties::QualifiedPrinter {
        printer_id: printer.id.clone(),
        endpoint: config.endpoint.parse()?,
        endpoint_generation: config.endpoint_generation,
        manufacturer: config.manufacturer.clone(),
        model: printer.model.clone(),
        firmware: config.firmware.clone(),
        qualification,
        credentials: Credentials::V2c(community),
    };
    Ok((client, qualified))
}

async fn printer_status(
    printer: &Printer,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let preferred = printer.preferred_endpoint()?;
    let supports_status = |endpoint: &PrinterEndpoint| {
        matches!(
            &endpoint.transport,
            PrinterTransport::Ipp { .. }
                | PrinterTransport::Usb { .. }
                | PrinterTransport::Tcp { .. }
                | PrinterTransport::File { .. }
                | PrinterTransport::Serial { .. }
        )
    };
    let endpoint = std::iter::once(preferred)
        .chain(printer.endpoints.iter())
        .find(|endpoint| supports_status(endpoint))
        .unwrap_or(preferred);
    match &endpoint.transport {
        PrinterTransport::Ipp {
            uri,
            certificate_pem,
        } => {
            let endpoint =
                mb_printer_cli::device::IppEndpoint::new(uri.clone(), certificate_pem.clone())?;
            let attributes =
                mb_printer_cli::device::ipp_query_endpoint(&endpoint, Duration::from_secs(5))?;
            Ok(
                json!({"printer": printer.name, "endpoint": uri, "reachable": true, "attributes": attributes}),
            )
        }
        PrinterTransport::Usb {
            device: Some(device),
            ..
        } => {
            let _ = device;
            #[cfg(feature = "usb")]
            return Ok(serde_json::to_value(printer_ops::usb_brother_status(
                Some(device),
            )?)?);
            #[cfg(not(feature = "usb"))]
            return Err("USB status requires the usb Cargo feature".into());
        }
        PrinterTransport::Tcp { address, .. } => {
            TcpTransport::connect(address, 128, Duration::from_secs(5))?;
            Ok(
                json!({"printer": printer.name, "endpoint": endpoint.transport.uri(), "reachable": true}),
            )
        }
        PrinterTransport::File { path } => Ok(json!({
            "printer": printer.name,
            "endpoint": endpoint.transport.uri(),
            "reachable": path.parent().is_none_or(Path::exists),
        })),
        PrinterTransport::Serial { path, baud } => {
            let mut target = SerialTransport::open(path, *baud, 128)?;
            Ok(serde_json::to_value(
                query_brother_status(&mut target).await?,
            )?)
        }
        _ => Ok(json!({
            "printer": printer.name,
            "endpoint": endpoint.transport.uri(),
            "reachable": null,
            "status": "status probing is unavailable for this endpoint",
        })),
    }
}

async fn printer_wifi(
    command: PrinterWifiCommand,
    store: &PrinterStore,
    format: OutputFormat,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        PrinterWifiCommand::Scan { printer, input } => {
            let scan = if let Some(input) = input {
                printer_ops::parse_wireless_scan(&fs::read(input)?)
            } else {
                let printer = store.resolve(printer.as_deref())?;
                let selector = usb_selector(printer)?;
                let _ = selector;
                #[cfg(feature = "usb")]
                {
                    printer_ops::usb_wireless_scan(Some(selector))?
                }
                #[cfg(not(feature = "usb"))]
                return Err("live wireless scans require the usb Cargo feature".into());
            };
            emit_serialized(format, &scan)?;
        }
        PrinterWifiCommand::Status { printer, input } => {
            let status = if let Some(input) = input {
                printer_ops::parse_wireless_status(&fs::read(input)?)
            } else {
                let printer = store.resolve(printer.as_deref())?;
                let selector = usb_selector(printer)?;
                let _ = selector;
                #[cfg(feature = "usb")]
                {
                    printer_ops::usb_wireless_status(Some(selector))?
                }
                #[cfg(not(feature = "usb"))]
                return Err("live wireless status requires the usb Cargo feature".into());
            };
            emit_serialized(format, &status)?;
        }
        PrinterWifiCommand::Encode {
            ssid,
            password_stdin,
        } => {
            let mut password = String::new();
            if password_stdin {
                use std::io::Read as _;
                std::io::stdin().read_to_string(&mut password)?;
                while password.ends_with(['\n', '\r']) {
                    password.pop();
                }
            }
            let obfuscated = password_stdin.then(|| {
                mb_printer_cli::device::xor_password(password.as_bytes())
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            });
            let data = json!({
                "ssid": ssid,
                "encodedSsid": mb_printer_cli::device::encode_ssid(&ssid),
                "obfuscatedPasswordHex": obfuscated,
                "warning": "reversible device obfuscation; treat as a credential",
            });
            emit_serialized(format, &data)?;
        }
        PrinterWifiCommand::Decode { input } => {
            let status = printer_ops::parse_wireless_status(&fs::read(input)?);
            emit_serialized(format, &status)?;
        }
        PrinterWifiCommand::Configure {
            printer,
            ssid,
            password_stdin,
            encryption,
            authentication,
            no_reboot,
            dry_run,
            capture,
        } => {
            let printer = store.resolve(printer.as_deref())?;
            let selector = usb_selector(printer)?;
            let _ = selector;
            let mut password = String::new();
            if password_stdin {
                use std::io::Read as _;
                std::io::stdin().read_to_string(&mut password)?;
                while password.ends_with(['\n', '\r']) {
                    password.pop();
                }
            } else if authentication != "open" {
                return Err(
                    "use --password-stdin so credentials never appear in process arguments".into(),
                );
            }
            let settings = mb_printer_core::protocol::brother::wifi::WirelessSettings {
                ssid,
                password,
                encryption: encryption.as_str().try_into()?,
                authentication: authentication.as_str().try_into()?,
                infrastructure: true,
                wireless_direct: false,
                reboot: !no_reboot,
            };
            if dry_run {
                let capture = capture.ok_or("--dry-run requires --capture")?;
                fs::write(&capture, settings.command()?)?;
                output::emit(
                    format,
                    &CommandOutput::new(
                        json!({"path": capture}),
                        format!("Wrote {}", capture.display()),
                        capture.display().to_string(),
                    ),
                )?;
            } else {
                #[cfg(feature = "usb")]
                printer_ops::usb_wireless_configure(selector, &settings)?;
                #[cfg(not(feature = "usb"))]
                return Err("Wi-Fi configuration requires the usb Cargo feature".into());
            }
        }
    }
    Ok(())
}

async fn density_test(
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    let model = options
        .model
        .as_deref()
        .ok_or("printer model is required")?;
    let printer = capabilities::by_id(model).ok_or("unknown printer model")?;
    let width_bytes = 40u16;
    let strip = mb_printer_core::protocol::Raster {
        width_bytes,
        height: 30,
        data: vec![0xff; usize::from(width_bytes) * 30],
    };
    for density in 1..=8 {
        let plan = protocol::plan(
            &printer,
            &strip,
            &Options {
                density,
                copies: 1,
                ..Options::default()
            },
        )?;
        let mut density_options = options.clone();
        density_options.density = density;
        if let Some(path) = &options.capture {
            density_options.capture = Some(path.with_extension(format!("density-{density}.json")));
        }
        execute_plan(&plan, &density_options).await?;
    }
    Ok(())
}

fn resolve_saved_printer(
    options: &mut mb_printer_cli::cli::PrintOptions,
    config: &config::Config,
) -> Result<(), Box<dyn std::error::Error>> {
    let configured_transport = options.transport.is_some()
        || (config.printer_defaults.transport.is_some()
            && (config.printer_defaults.address.is_some()
                || config.printer_defaults.device.is_some()));
    let configured_model = options.model.is_some() || config.printer_defaults.model.is_some();
    if options.printer.is_none() && (configured_transport || (options.dry_run && configured_model))
    {
        return Ok(());
    }
    let store = PrinterStore::load(printer_store_path(config)?)?;
    let printer = store.resolve(options.printer.as_deref())?;
    if options.model.is_none() {
        options.model = Some(printer.model.clone());
    }
    if options.transport.is_none() {
        options.transport = Some(printer.preferred_endpoint()?.transport.uri());
    }
    let mut printer_config = config.clone();
    printer_config.printer_defaults = printer.settings.clone();
    apply_config_defaults(options, &printer_config)?;
    options.printer = None;
    Ok(())
}

fn select_laposte_slots(
    mut stamps: Vec<mb_studio_render::v5::laposte::Stamp>,
    values: &[String],
) -> Result<Vec<mb_studio_render::v5::laposte::Stamp>, Box<dyn std::error::Error>> {
    if values.is_empty() {
        return Ok(stamps);
    }
    let selectors = values
        .iter()
        .map(|value| {
            let (page, slot) = value
                .split_once(':')
                .ok_or("slot selector must be page:slot")?;
            let page = page.parse::<u32>()?;
            let slot = slot.parse::<u16>()?;
            if page == 0 || slot == 0 {
                return Err("slot selector values are one-based".into());
            }
            Ok((page, slot))
        })
        .collect::<Result<std::collections::HashSet<_>, Box<dyn std::error::Error>>>()?;
    stamps.retain(|stamp| selectors.contains(&(stamp.page, stamp.slot)));
    Ok(stamps)
}

fn validate_document(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > 6 * 1024 * 1024 {
        return Err("document exceeds 6 MiB CLI limit".into());
    }
    load_document(path)?;
    Ok(())
}

fn load_document(path: &Path) -> Result<Document, Box<dyn std::error::Error>> {
    let text = fs::read_to_string(path)?;
    let document = Document::from_json(&text).map_err(|error| -> Box<dyn std::error::Error> {
        if is_v3_document(&text) {
            "Version 3 label documents are no longer supported.".into()
        } else {
            error.into()
        }
    })?;
    // A v3 file shaped like v4 or v5 parses; it gets the same message.
    if document.version == 3 {
        return Err("Version 3 label documents are no longer supported.".into());
    }
    document.validate().map_err(|errors| {
        errors
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    Ok(document)
}

/// A v3 document is one whose top-level `version` is 3, as the SDK's former
/// v3 importer recognised it.
fn is_v3_document(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .is_ok_and(|value| value.get("version").and_then(serde_json::Value::as_u64) == Some(3))
}

fn load_print_input(
    path: &Path,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<Document, Box<dyn std::error::Error>> {
    if path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("json"))
    {
        return load_document(path);
    }
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path)?;
    let is_svg = path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("svg"));
    let dpi = options.dpi.unwrap_or(203);
    let (width_mm, height_mm) = if let (Some(w), Some(h)) = (options.width_mm, options.height_mm) {
        (w, h)
    } else if !is_svg {
        let image = image::load_from_memory(&bytes)?;
        (
            f64::from(image.width()) * 25.4 / f64::from(dpi),
            f64::from(image.height()) * 25.4 / f64::from(dpi),
        )
    } else {
        return Err("SVG input requires --width-mm and --height-mm".into());
    };
    if width_mm <= 0.0 || height_mm <= 0.0 {
        return Err("input physical dimensions must be positive".into());
    }
    let width = (width_mm * 1000.0).round() as i64;
    let height = (height_mm * 1000.0).round() as i64;
    let media_type = if is_svg {
        "image/svg+xml"
    } else if path
        .extension()
        .is_some_and(|value| value.eq_ignore_ascii_case("png"))
    {
        "image/png"
    } else {
        "image/jpeg"
    };
    let kind = if is_svg { "svg" } else { "image" };
    let value = json!({"version":4,"name":path.file_stem().and_then(|value|value.to_str()).unwrap_or("Imported input"),"media":{"width":width,"height":height,"unit":"micrometre","dpi":dpi,"orientation":"portrait","printableBounds":{"x":0,"y":0,"width":width,"height":height},"shape":"rectangle","continuous":false,"zones":[]},"coordinateSystem":{"unit":"micrometre","origin":"top-left","rounding":"half-away-from-zero"},"elements":[{"type":kind,"id":"input","transform":{"x":0,"y":0,"width":width,"height":height},"zOrder":0,"resource":"input-resource"}],"resources":[{"id":"input-resource","mediaType":media_type,"sha256":format!("{:x}",Sha256::digest(&bytes)),"dataBase64":base64::engine::general_purpose::STANDARD.encode(bytes)}],"fields":[],"extensions":{}});
    let document = Document::from_json(&value.to_string())?;
    document.validate().map_err(|errors| {
        errors
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    Ok(document)
}

fn parse_assignment(value: &str) -> Result<(String, String), Box<dyn std::error::Error>> {
    let (key, value) = value.split_once('=').ok_or("expected KEY=VALUE")?;
    if key.trim().is_empty() {
        return Err("empty assignment key".into());
    }
    Ok((key.trim().to_owned(), value.to_owned()))
}
fn normalized_header(value: &str) -> String {
    value
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_owned()
}
fn expand_batch(
    document: &Document,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<Vec<(Document, u16)>, Box<dyn std::error::Error>> {
    use std::collections::BTreeMap;
    let base = options
        .data
        .iter()
        .map(|value| parse_assignment(value))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mappings = options
        .mappings
        .iter()
        .map(|value| parse_assignment(value))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let filter = options
        .filter
        .as_deref()
        .map(parse_assignment)
        .transpose()?;
    let mut records = Vec::new();
    if let Some(path) = &options.csv {
        let mut reader = csv::Reader::from_path(path)?;
        let headers = reader
            .headers()?
            .iter()
            .map(normalized_header)
            .collect::<Vec<_>>();
        for row in reader.records() {
            let row = row?;
            let mut fields = base.clone();
            for (header, value) in headers.iter().zip(row.iter()) {
                fields.insert(header.clone(), value.to_owned());
            }
            for (target, source) in &mappings {
                fields.insert(
                    target.clone(),
                    fields
                        .get(&normalized_header(source))
                        .cloned()
                        .unwrap_or_default(),
                );
            }
            if filter
                .as_ref()
                .is_some_and(|(key, value)| fields.get(key) != Some(value))
            {
                continue;
            }
            records.push(fields);
            if options.limit.is_some_and(|limit| records.len() >= limit) {
                break;
            }
        }
    } else {
        records.push(base)
    }
    let mut output = Vec::new();
    for fields in records {
        for required in &document.fields {
            if !fields.contains_key(&required.key) {
                return Err(format!("missing required field {}", required.key).into());
            }
        }
        let mut value = serde_json::to_value(document)?;
        evaluate_json_templates(&mut value, &fields)?;
        let rendered = Document::from_json(&value.to_string())?;
        let copies = options
            .copies_from
            .as_ref()
            .and_then(|key| fields.get(key))
            .map(|value| value.parse::<u16>())
            .transpose()?
            .unwrap_or(options.copies);
        if copies == 0 {
            return Err("record copies must be positive".into());
        }
        output.push((rendered, copies));
    }
    Ok(output)
}
fn evaluate_json_templates(
    value: &mut serde_json::Value,
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<(), Box<dyn std::error::Error>> {
    match value {
        serde_json::Value::String(text) if text.contains("{{") => {
            *text = mb_studio_render::v5::template::evaluate(text, fields)?
        }
        serde_json::Value::Array(values) => {
            for value in values {
                evaluate_json_templates(value, fields)?
            }
        }
        serde_json::Value::Object(values) => {
            for value in values.values_mut() {
                evaluate_json_templates(value, fields)?
            }
        }
        _ => {}
    }
    Ok(())
}
fn apply_config_defaults(
    options: &mut mb_printer_cli::cli::PrintOptions,
    config: &config::Config,
) -> Result<(), Box<dyn std::error::Error>> {
    let defaults = &config.printer_defaults;
    if options.model.is_none() {
        options.model = defaults.model.clone()
    }
    if options.transport.is_none() {
        let kind = defaults.transport.as_deref();
        let address = defaults.address.as_deref().or(defaults.device.as_deref());
        if let (Some(kind), Some(address)) = (kind, address) {
            options.transport = Some(match kind {
                "tcp" => format!("tcp://{address}"),
                "file" => format!("file:{address}"),
                "bluetooth" => format!("rfcomm:{address}"),
                _ => format!("{kind}:{address}"),
            });
        }
    }
    if options.density == 6
        && let Some(value) = defaults.density
    {
        options.density = value;
    }
    if options.dither.is_none() {
        options.dither = defaults.dither.clone();
    }
    if options.dpi.is_none() {
        options.dpi = defaults.dpi;
    }
    if options.feed.is_none() {
        options.feed = defaults.feed.and_then(|value| u8::try_from(value).ok());
    }
    if options.speed.is_none() {
        options.speed = defaults.speed;
    }
    if !options.continuous {
        options.continuous = defaults.continuous.unwrap_or(false);
    }
    if options.align.is_none() {
        options.align = defaults.align.clone();
    }
    if options.offset_x == 0 {
        options.offset_x = defaults
            .offset_x
            .and_then(|value| u16::try_from(value.round() as i64).ok())
            .unwrap_or(0);
    }
    if options.offset_y == 0 {
        options.offset_y = defaults
            .offset_y
            .and_then(|value| u16::try_from(value.round() as i64).ok())
            .unwrap_or(0);
    }
    if options.gap_mm.is_none() {
        options.gap_mm = defaults.gap_mm;
    }
    if options.tspl_offset_mm.is_none() {
        options.tspl_offset_mm = defaults.tspl_offset_mm;
    }
    if options.baud == 115_200 {
        options.baud = defaults.baud.unwrap_or(options.baud);
    }
    if options.payload_limit == 512 {
        options.payload_limit = defaults.payload_limit.unwrap_or(options.payload_limit);
    }
    if options.data.is_empty() {
        options.data = defaults
            .data
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
    }
    Ok(())
}

fn plan_document(
    document: &Document,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<Plan, Box<dyn std::error::Error>> {
    let model = options
        .model
        .as_deref()
        .ok_or("--model is required for planning and printing")?;
    let printer =
        capabilities::by_id(model).ok_or_else(|| format!("unknown printer model {model}"))?;
    let mut mono = raster::render_with_dither(
        document,
        options.dpi.unwrap_or(printer.dpi),
        options.dither.as_deref(),
    )?;
    let brother_62x29 = printer.protocol == mb_printer_core::capabilities::Protocol::Brother && {
        let width = document.media.width;
        let height = document.media.height;
        (width.abs_diff(62_000) <= 1_500 && height.abs_diff(29_000) <= 1_500)
            || (width.abs_diff(29_000) <= 1_500 && height.abs_diff(62_000) <= 1_500)
    };
    if brother_62x29 {
        use mb_studio_render::v5::raster::Fit;
        // Brother's DK-11209/62x29 table: a 696x271 printable rectangle,
        // positioned 12 + 44 dots from the right edge on wide QL heads.
        mono = raster::fit_to_box(&mono, 696, 271)?;
        mono = mono.place_on_head(1296, Fit::Right, -56, 0)?;
    } else {
        mono = transform_for_printer(mono, &printer, options)?;
    }
    let head = printer
        .width_px()
        .ok_or("printer has media-dependent head width")?;
    let packed = mb_printer_core::protocol::Raster {
        width_bytes: head.div_ceil(8) as u16,
        height: mono.height,
        data: mono.pack_msb()?,
    };
    let brother_media = if printer.protocol == mb_printer_core::capabilities::Protocol::Brother {
        let millimetres = |value: i64| -> Result<u8, Box<dyn std::error::Error>> {
            Ok(u8::try_from(value.saturating_add(500) / 1000)?)
        };
        Some(mb_printer_core::protocol::BrotherMedia {
            width_mm: if brother_62x29 {
                62
            } else {
                millimetres(document.media.width)?
            },
            length_mm: if document.media.continuous || options.continuous {
                0
            } else if brother_62x29 {
                29
            } else {
                millimetres(document.media.height)?
            },
            continuous: document.media.continuous || options.continuous,
            feed_margin: 0,
        })
    } else {
        None
    };
    let protocol_options = Options {
        density: options.density,
        feed: options.feed.unwrap_or(Options::default().feed),
        speed: options.speed.unwrap_or(Options::default().speed),
        copies: options.copies,
        continuous: options.continuous || document.media.continuous,
        gap_tenths_mm: millimetres_to_tenths(options.gap_mm, Options::default().gap_tenths_mm)?,
        offset_tenths_mm: millimetres_to_tenths(
            options.tspl_offset_mm,
            Options::default().offset_tenths_mm,
        )?,
        offset_x: options.offset_x,
        offset_y: options.offset_y,
        label_width_tenths_mm: u16::try_from(document.media.width / 100).ok(),
        label_height_tenths_mm: u16::try_from(document.media.height / 100).ok(),
        brother_media,
        cut: !options.no_cut,
        cut_every: options.cut_every.unwrap_or(Options::default().cut_every),
        compress: !options.no_compress,
        ..Options::default()
    };
    Ok(protocol::plan(&printer, &packed, &protocol_options)?)
}

fn plan_stamp(
    stamp: &mb_studio_render::v5::laposte::Stamp,
    printer: &mb_printer_core::capabilities::PrinterDefinition,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<Plan, Box<dyn std::error::Error>> {
    use mb_studio_render::v5::raster::Dither;
    let mono = stamp.raster.dither(Dither::Threshold(128))?;
    let fitted = transform_for_printer(mono, printer, options)?;
    let head = printer
        .width_px()
        .ok_or("printer has media-dependent head width")?;
    let packed = mb_printer_core::protocol::Raster {
        width_bytes: head.div_ceil(8) as u16,
        height: fitted.height,
        data: fitted.pack_msb()?,
    };
    Ok(protocol::plan(
        printer,
        &packed,
        &Options {
            density: options.density,
            feed: options.feed.unwrap_or(Options::default().feed),
            speed: options.speed.unwrap_or(Options::default().speed),
            copies: options.copies,
            continuous: options.continuous,
            gap_tenths_mm: millimetres_to_tenths(options.gap_mm, Options::default().gap_tenths_mm)?,
            offset_tenths_mm: millimetres_to_tenths(
                options.tspl_offset_mm,
                Options::default().offset_tenths_mm,
            )?,
            offset_x: options.offset_x,
            offset_y: options.offset_y,
            label_width_tenths_mm: Some(635),
            label_height_tenths_mm: Some(339),
            cut: !options.no_cut,
            cut_every: options.cut_every.unwrap_or(Options::default().cut_every),
            compress: !options.no_compress,
            ..Options::default()
        },
    )?)
}

fn transform_for_printer(
    mut mono: mb_studio_render::v5::raster::MonoRaster,
    printer: &mb_printer_core::capabilities::PrinterDefinition,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<mb_studio_render::v5::raster::MonoRaster, Box<dyn std::error::Error>> {
    use mb_studio_render::v5::raster::{Fit, Rotation};
    mono = match options.rotation.unwrap_or(0) {
        0 => mono,
        90 => mono.rotate(Rotation::Clockwise90),
        180 => mono.rotate(Rotation::Half),
        270 => mono.rotate(Rotation::CounterClockwise90),
        value => return Err(format!("rotation must be 0, 90, 180, or 270 (got {value})").into()),
    };
    if printer.rotated {
        mono = mono.rotate(Rotation::Clockwise90);
    }
    let head = printer
        .width_px()
        .ok_or("printer has media-dependent head width")?;
    if mono.width > head {
        if !options.fit {
            return Err(format!(
                "rendered width {} exceeds printer head {head}; pass --fit",
                mono.width
            )
            .into());
        }
        mono = raster::scale_to_width(&mono, head)?;
    }
    let fit = match options.align.as_deref() {
        Some("left") => Fit::Left,
        Some("center") => Fit::Center,
        Some("right") => Fit::Right,
        Some(value) => return Err(format!("unknown alignment {value}").into()),
        None => match printer.alignment {
            mb_printer_core::capabilities::Alignment::Left => Fit::Left,
            mb_printer_core::capabilities::Alignment::Center => Fit::Center,
            mb_printer_core::capabilities::Alignment::Right => Fit::Right,
        },
    };
    let (offset_x, offset_y) = if printer.protocol == mb_printer_core::capabilities::Protocol::Tspl
    {
        (0, 0)
    } else {
        (i32::from(options.offset_x), i32::from(options.offset_y))
    };
    Ok(mono.place_on_head_byte_aligned(head, fit, offset_x, offset_y)?)
}

fn millimetres_to_tenths(
    value: Option<f64>,
    default: i16,
) -> Result<i16, Box<dyn std::error::Error>> {
    let Some(value) = value else {
        return Ok(default);
    };
    if !value.is_finite() {
        return Err("millimetre protocol option must be finite".into());
    }
    Ok(i16::try_from((value * 10.0).round() as i64)?)
}

async fn execute_plan(
    plan: &Plan,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    let total_bytes = plan
        .actions
        .iter()
        .map(|action| match action {
            mb_printer_core::protocol::Action::CommandWrite { bytes, .. }
            | mb_printer_core::protocol::Action::RasterWrite { bytes, .. } => bytes.len() as u64,
            _ => 0,
        })
        .sum::<u64>();
    let span = tracing::info_span!(
        "cli.print.execute",
        protocol = ?plan.protocol,
        copies = options.copies,
        action_count = plan.actions.len(),
        total_bytes,
        outcome = tracing::field::Empty,
        duration_ms = tracing::field::Empty,
    );
    let started = Instant::now();
    let result = execute_plan_inner(plan, options)
        .instrument(span.clone())
        .await;
    span.record(
        "outcome",
        if result.is_ok() {
            "completed"
        } else {
            "failed"
        },
    );
    span.record(
        "duration_ms",
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    );
    if result.is_ok() {
        tracing::info!(parent: &span, "CLI print execution completed");
    } else {
        tracing::warn!(parent: &span, "CLI print execution failed");
    }
    result
}

async fn execute_plan_inner(
    plan: &Plan,
    options: &mb_printer_cli::cli::PrintOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    if options.dry_run {
        let mut target = CaptureTransport::new(options.payload_limit);
        if matches!(
            plan.protocol,
            mb_printer_core::capabilities::Protocol::Brother
        ) {
            let mut response = vec![0; 32];
            response[..3].copy_from_slice(&[0x80, 0x20, 0x42]);
            target.response = Some(response);
        }
        let progress = mb_printer_native::execute(plan, &mut target).await?;
        let encoded = transport::capture_json(plan, &target)?;
        if let Some(path) = &options.capture {
            fs::write(path, encoded)?;
        } else {
            let capture: serde_json::Value = serde_json::from_slice(&encoded)?;
            emit_serialized(options.result_format, &capture)?;
        }
        tracing::info!(
            bytes_written = progress.bytes_written,
            last_completed_action = ?progress.last_completed_action,
            "dry-run execution completed"
        );
        return Ok(());
    }
    let uri = options
        .transport
        .as_deref()
        .or(options.printer.as_deref())
        .ok_or("--transport is required unless --dry-run is used")?;
    let progress = if let Some(path) = uri.strip_prefix("file:") {
        let mut target = WriteTransport::file(Path::new(path), options.payload_limit)?;
        mb_printer_native::execute(plan, &mut target).await?
    } else if uri.starts_with("ipp://") || uri.starts_with("ipps://") {
        execute_ipp_plan(plan, uri, options.payload_limit).await?
    } else if let Some(address) = uri.strip_prefix("tcp://") {
        if plan.protocol == mb_printer_core::capabilities::Protocol::Brother
            && address
                .rsplit_once(':')
                .is_some_and(|(_, port)| port == "631")
        {
            execute_ipp_plan(
                plan,
                &format!("ipp://{address}/ipp/print"),
                options.payload_limit,
            )
            .await?
        } else {
            let mut target =
                TcpTransport::connect(address, options.payload_limit, Duration::from_secs(5))?;
            mb_printer_native::execute(plan, &mut target).await?
        }
    } else if let Some(path) = uri.strip_prefix("serial:") {
        let mut target =
            SerialTransport::open(Path::new(path), options.baud, options.payload_limit)?;
        mb_printer_native::execute(plan, &mut target).await?
    } else if let Some(spec) = uri.strip_prefix("rfcomm:") {
        #[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
        {
            let (address, channel) = parse_rfcomm(spec)?;
            let mut target = mb_printer_native::transports::rfcomm::RfcommTransport::bind(
                0,
                address,
                channel,
                options.payload_limit,
            )?;
            mb_printer_native::execute(plan, &mut target).await?
        }
        #[cfg(not(all(feature = "bluetooth-linux", target_os = "linux")))]
        {
            let _ = spec;
            return Err("RFCOMM requires the bluetooth-linux feature on Linux".into());
        }
    } else if let Some(address) = uri.strip_prefix("ble:") {
        #[cfg(feature = "bluetooth")]
        {
            let mut target =
                transport::bluetooth::BleTransport::connect(address, options.payload_limit).await?;
            mb_printer_native::execute(plan, &mut target).await?
        }
        #[cfg(not(feature = "bluetooth"))]
        {
            let _ = address;
            return Err("BLE support requires the bluetooth Cargo feature".into());
        }
    } else if uri.starts_with("usb-device:") {
        #[cfg(feature = "usb")]
        {
            printer_ops::usb_print(uri, plan)?
        }
        #[cfg(not(feature = "usb"))]
        {
            return Err("USB support requires the usb Cargo feature".into());
        }
    } else if let Some(spec) = uri.strip_prefix("usb:") {
        #[cfg(feature = "usb")]
        {
            let parts = spec.split(':').collect::<Vec<_>>();
            if !(4..=5).contains(&parts.len()) {
                return Err("USB transport is usb:VID:PID:INTERFACE:OUT[:IN]".into());
            }
            let hex = |value: &str| u16::from_str_radix(value.trim_start_matches("0x"), 16);
            let vid = hex(parts[0])?;
            let pid = hex(parts[1])?;
            let interface = u8::try_from(hex(parts[2])?)?;
            let out = u8::try_from(hex(parts[3])?)?;
            let input = if let Some(value) = parts.get(4) {
                Some(u8::try_from(hex(value)?)?)
            } else {
                None
            };
            let mut target = transport::usb::UsbTransport::open(
                vid,
                pid,
                interface,
                out,
                input,
                options.payload_limit,
            )?;
            mb_printer_native::execute(plan, &mut target).await?
        }
        #[cfg(not(feature = "usb"))]
        {
            let _ = spec;
            return Err("USB support requires the usb Cargo feature".into());
        }
    } else {
        return Err(
            "transport must use file:, tcp://, ipp://, ipps://, serial:, rfcomm:, ble:, or usb:"
                .into(),
        );
    };
    tracing::info!(
        bytes_written = progress.bytes_written,
        last_completed_action = ?progress.last_completed_action,
        "print execution completed"
    );
    Ok(())
}

async fn execute_ipp_plan(
    plan: &Plan,
    uri: &str,
    payload_limit: usize,
) -> Result<mb_printer_native::Progress, Box<dyn std::error::Error>> {
    if plan.protocol != mb_printer_core::capabilities::Protocol::Brother {
        return Err("IPP octet-stream printing currently requires a Brother raster plan".into());
    }
    let endpoint = mb_printer_cli::device::IppEndpoint::new(uri, None)?;
    let attributes = mb_printer_cli::device::ipp_query_endpoint(&endpoint, Duration::from_secs(5))?;
    let media = attributes
        .get("media-ready")
        .or_else(|| attributes.get("media-default"))
        .and_then(|values| {
            values.iter().find_map(|value| match value {
                mb_printer_cli::device::IppValue::Text(value) => Some(value.clone()),
                mb_printer_cli::device::IppValue::Integer(_) => None,
            })
        })
        .ok_or("IPP printer did not report loaded media")?;
    let mut capture = CaptureTransport::new(payload_limit);
    let mut response = vec![0; 32];
    response[..3].copy_from_slice(&[0x80, 0x20, 0x42]);
    capture.response = Some(response);
    let progress = mb_printer_native::execute(plan, &mut capture).await?;
    let document = capture
        .events
        .iter()
        .filter_map(|event| match event {
            PhysicalEvent::Write { bytes } => Some(bytes.as_slice()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let result = mb_printer_cli::device::ipp_print_job_endpoint(
        &endpoint,
        &document,
        &media,
        Duration::from_secs(15),
    )?;
    let job_id = result
        .get("job-id")
        .and_then(|values| values.first())
        .and_then(|value| match value {
            mb_printer_cli::device::IppValue::Integer(value) => Some(*value),
            mb_printer_cli::device::IppValue::Text(_) => None,
        });
    tracing::info!(job_id = ?job_id, "IPP job accepted");
    Ok(progress)
}

#[cfg(all(feature = "bluetooth-linux", target_os = "linux"))]
fn parse_rfcomm(spec: &str) -> Result<(&str, u8), Box<dyn std::error::Error>> {
    let (address, channel) = spec.rsplit_once('@').unwrap_or((spec, "1"));
    if address.is_empty()
        || !address
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b':')
    {
        return Err("RFCOMM selector is rfcomm:MAC[@CHANNEL]".into());
    }
    let channel = channel.parse::<u8>()?;
    if channel == 0 || channel > 30 {
        return Err("RFCOMM channel must be 1..30".into());
    }
    Ok((address, channel))
}

#[cfg(feature = "usb")]
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        options.mode(0o600);
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }
}

async fn query_brother_status<T: mb_printer_native::Transport>(
    transport: &mut T,
) -> Result<mb_printer_core::protocol::brother::status::BrotherStatus, Box<dyn std::error::Error>> {
    transport.write(b"\x1biS", WriteKind::Command).await?;
    match transport.wait_response(Duration::from_secs(3)).await? {
        mb_printer_native::WaitOutcome::Response(bytes) => {
            Ok(printer_ops::parse_brother_status(&bytes)?)
        }
        mb_printer_native::WaitOutcome::Timeout => Err("Brother status timed out".into()),
        mb_printer_native::WaitOutcome::Unavailable => {
            Err("transport cannot read Brother status".into())
        }
    }
}

/// The plan bytes `print` sends for the v5 corpus, recorded through
/// `expand_batch` and `plan_document` before the document code moved to
/// mb-studio-render (story E2-21), so the move is proved to print the same
/// commands and dots.
#[cfg(test)]
mod plan_records {
    use super::{expand_batch, load_print_input, plan_document};
    use clap::Parser as _;
    use mb_printer_cli::cli::{Cli, Command};
    use sha2::{Digest as _, Sha256};
    use std::path::{Path, PathBuf};

    /// Three protocols: the M03's m-series, the PM-241's TSPL and the
    /// QL-1100's Brother raster.
    const MODELS: [&str; 3] = ["m03", "pm241", "ql-1100"];
    /// The command's defaults, then `--fit`, which scales a render wider
    /// than the head, as most of the corpus is on the M03.
    const FLAGS: [&[&str]; 2] = [&[], &["--fit"]];
    const RECORDS: &str = "tests/fixtures/plan-records.json";

    /// The 18 documents the editor sends when it prints, in the Studio SDK
    /// checkout beside this repository, as CI links it.
    fn corpus() -> Vec<PathBuf> {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mb-studio-sdk/tools/convert-v5/fixtures/v5");
        let mut files = std::fs::read_dir(&directory)
            .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".thermal-input.json"))
            })
            .collect::<Vec<_>>();
        files.sort();
        assert_eq!(files.len(), 18, "the v5 corpus has 18 thermal inputs");
        files
    }

    /// One `--data KEY=VALUE`, with a fixed value, `KEY-42`, for each field
    /// the document declares and each key its templates name, so a
    /// templated document expands as `print` needs it to. product-label
    /// names `price_short`, which it does not declare.
    fn data(path: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(path).unwrap();
        let document: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut keys = document["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|field| field["key"].as_str().unwrap().to_owned())
            .collect::<std::collections::BTreeSet<_>>();
        let mut rest = text.as_str();
        while let Some(start) = rest.find("{{") {
            let Some(end) = rest[start..].find("}}") else {
                break;
            };
            keys.insert(rest[start + 2..start + end].trim().to_owned());
            rest = &rest[start + end + 2..];
        }
        keys.into_iter()
            .flat_map(|key| ["--data".to_owned(), format!("{key}={key}-42")])
            .collect()
    }

    /// Plans `path` for `model` as `mb-printer print PATH --model MODEL`
    /// does with the document's `--data`, `flags` and the command's own
    /// defaults: `expand_batch`, then `plan_document` for each expanded
    /// document with its copies. Keeps each plan JSON's length and SHA-256,
    /// or the error text where the command stops.
    fn records(path: &Path, model: &str, flags: &[&str]) -> Vec<serde_json::Value> {
        let data = data(path);
        let arguments = [
            "mb-printer",
            "print",
            path.to_str().unwrap(),
            "--model",
            model,
        ]
        .into_iter()
        .chain(data.iter().map(String::as_str))
        .chain(flags.iter().copied());
        let cli = Cli::try_parse_from(arguments).unwrap();
        let Command::Print(args) = cli.command else {
            unreachable!("parsed a print command")
        };
        let file = path.file_name().unwrap().to_str().unwrap();
        let data = data.iter().skip(1).step_by(2).collect::<Vec<_>>();
        let entry = |document: usize, outcome: serde_json::Value| {
            let mut entry = serde_json::json!({
                "file": file,
                "model": model,
                "flags": flags,
                "data": data,
                "document": document,
            });
            entry
                .as_object_mut()
                .unwrap()
                .extend(outcome.as_object().unwrap().clone());
            entry
        };
        let error =
            |error: Box<dyn std::error::Error>| serde_json::json!({ "error": error.to_string() });
        let batch = match load_print_input(&args.input, &args.options)
            .and_then(|document| expand_batch(&document, &args.options))
        {
            Ok(batch) => batch,
            Err(failure) => return vec![entry(0, error(failure))],
        };
        batch
            .into_iter()
            .enumerate()
            .map(|(index, (document, copies))| {
                let mut options = args.options.clone();
                options.copies = copies;
                let outcome = match plan_document(&document, &options) {
                    Ok(plan) => {
                        let bytes = serde_json::to_vec(&plan).unwrap();
                        serde_json::json!({
                            "planBytes": bytes.len(),
                            "planSha256": format!("{:x}", Sha256::digest(&bytes)),
                        })
                    }
                    Err(failure) => error(failure),
                };
                entry(index + 1, outcome)
            })
            .collect()
    }

    /// `UPDATE_PLAN_RECORDS=1` rewrites the records.
    #[test]
    fn corpus_plans_match_the_records() {
        let actual = corpus()
            .iter()
            .flat_map(|path| {
                MODELS.iter().flat_map(move |model| {
                    FLAGS
                        .iter()
                        .flat_map(move |flags| records(path, model, flags))
                })
            })
            .collect::<Vec<_>>();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(RECORDS);
        if std::env::var_os("UPDATE_PLAN_RECORDS").is_some() {
            let mut text = serde_json::to_string_pretty(&actual).unwrap();
            text.push('\n');
            std::fs::write(&path, text).unwrap();
            return;
        }
        let expected: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(expected.len(), actual.len(), "record count");
        for (expected, actual) in expected.iter().zip(&actual) {
            assert_eq!(
                expected, actual,
                "plan record of {} document {} on {} with {} changed",
                expected["file"], expected["document"], expected["model"], expected["flags"]
            );
        }
    }
}

#[cfg(test)]
mod observability_tests {
    use clap::Parser as _;

    #[test]
    fn tracing_initialization_is_idempotent() {
        let cli =
            mb_printer_cli::cli::Cli::try_parse_from(["mb-printer", "model", "list"]).unwrap();
        super::init_tracing(&cli);
        super::init_tracing(&cli);
    }
}
