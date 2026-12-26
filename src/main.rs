// src: https://www.linuxuprising.com/2021/02/how-to-limit-battery-charging-set.html

mod linux_service;

use anyhow::{Context, Error, Ok, Result};
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::{CompleteEnv, Shell, env::Shells};
use regex::Regex;

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{self, Stdio},
};

use linux_service::LinuxService;

#[derive(Clone, Debug, PartialEq)]
struct Percent(u8);
impl std::str::FromStr for Percent {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const ERR_MSG: &str = "Percent must be a number between 0 and 100";
        let value = s.parse().map_err(|_| ERR_MSG)?;
        if value > 100 {
            return std::result::Result::Err(ERR_MSG.to_owned());
        }
        std::result::Result::Ok(Self(value))
    }
}
impl std::fmt::Display for Percent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Group the digits of an integer value with `separator`, e.g. `10000` -> `10,000`.
/// Non-numeric values are returned unchanged.
fn group_digits(value: &str, separator: &str) -> String {
    if separator.is_empty() {
        return value.to_owned();
    }

    let (sign, digits) = match value.strip_prefix('-') {
        Some(digits) => ("-", digits),
        None => ("", value),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.to_owned();
    }

    let mut grouped = String::with_capacity(value.len() + separator.len() * (digits.len() / 3));
    grouped.push_str(sign);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push_str(separator);
        }
        grouped.push(digit);
    }
    grouped
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
enum InfoField {
    Manufacturer,
    ModelName,
    SerialNumber,
    Technology,
    Type,
    Present,
    Status,
    Capacity,
    CapacityLevel,
    ChargeControlEndThreshold,
    EnergyNow,
    EnergyFull,
    EnergyFullDesign,
    PowerNow,
    VoltageNow,
    VoltageMinDesign,
    CycleCount,
    Alarm,
}

impl InfoField {
    const ALL: [Self; 18] = [
        // Identity
        Self::Manufacturer,
        Self::ModelName,
        Self::SerialNumber,
        Self::Technology,
        Self::Type,
        // Current state
        Self::Present,
        Self::Status,
        Self::Capacity,
        Self::CapacityLevel,
        Self::ChargeControlEndThreshold,
        // Energy, power and voltage
        Self::EnergyNow,
        Self::EnergyFull,
        Self::EnergyFullDesign,
        Self::PowerNow,
        Self::VoltageNow,
        Self::VoltageMinDesign,
        // Health
        Self::CycleCount,
        Self::Alarm,
    ];

    const fn file_name(self) -> &'static str {
        match self {
            Self::Manufacturer => "manufacturer",
            Self::ModelName => "model_name",
            Self::SerialNumber => "serial_number",
            Self::Technology => "technology",
            Self::Type => "type",
            Self::Present => "present",
            Self::Status => "status",
            Self::Capacity => "capacity",
            Self::CapacityLevel => "capacity_level",
            Self::ChargeControlEndThreshold => "charge_control_end_threshold",
            Self::EnergyNow => "energy_now",
            Self::EnergyFull => "energy_full",
            Self::EnergyFullDesign => "energy_full_design",
            Self::PowerNow => "power_now",
            Self::VoltageNow => "voltage_now",
            Self::VoltageMinDesign => "voltage_min_design",
            Self::CycleCount => "cycle_count",
            Self::Alarm => "alarm",
        }
    }

    fn human_value(self, value: &str) -> String {
        let (unit, divisor) = match self {
            Self::Alarm | Self::EnergyFull | Self::EnergyFullDesign | Self::EnergyNow => {
                ("Wh", 1_000_000.0)
            }
            Self::PowerNow => ("W", 1_000_000.0),
            Self::VoltageMinDesign | Self::VoltageNow => ("V", 1_000_000.0),
            Self::Capacity | Self::ChargeControlEndThreshold => ("%", 1.0),
            Self::CycleCount => ("cycles", 1.0),
            _ => return value.to_owned(),
        };

        let Some(number) = value.parse::<f64>().ok() else {
            return value.to_owned();
        };
        let number = format_decimal(number / divisor);

        if unit == "%" {
            format!("{number}%")
        } else {
            format!("{number} {unit}")
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum InfoMode {
    /// Print raw values
    #[default]
    Plain,
    /// Group digits with commas
    Comma,
    /// Print values with human-readable units
    Human,
}

impl InfoMode {
    fn format_value(self, field: InfoField, value: &str) -> String {
        match self {
            Self::Plain => value.to_owned(),
            Self::Comma => group_digits(value, ","),
            Self::Human => field.human_value(value),
        }
    }
}

fn format_decimal(number: f64) -> String {
    format!("{number:.2}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Change battery charge limit
    Set {
        #[arg(short, long, default_value_t = false)]
        /// Persist after system reboot, i.e. create a systemd service
        persist: bool,
        /// Battery charge % limit [0, 100]
        value: Percent,
    },
    /// Print current battery charge limit
    Get,
    /// Restore 100% battery limit and remove systemd service
    Clean,
    /// Print battery info
    Info {
        /// Output mode
        #[arg(short, long, value_enum, default_value_t = InfoMode::Plain)]
        mode: InfoMode,
        /// Print only selected fields, in the given order (comma-separated)
        #[arg(
            short,
            long,
            value_delimiter = ',',
            num_args = 1..,
            value_name = "FIELD,..."
        )]
        fields: Option<Vec<InfoField>>,
    },
    /// Generate shell completions
    #[command(long_about = "Generate shell completions
        Example:
        $ batterrier completions zsh > _batterrier
        $ sudo mv _batterrier /usr/local/share/zsh/site-functions")]
    Completions { shell: Shell },
}

struct BatteryLimiter {
    bat_path: PathBuf,
}
impl BatteryLimiter {
    const SERVICE_FILENAME: &'static str = "battery-charge-threshold.service";
    const SERVICE_PATH: &'static str =
        const_format::formatcp!("/etc/systemd/system/{}", BatteryLimiter::SERVICE_FILENAME);

    fn new() -> Result<Self> {
        // Path to the battery charge limit file is `/sys/class/power_supply/BAT?/charge_control_end_threshold`
        // where  `BAT?` is one of `BAT0`, `BAT1`, `BATT`, `BATC`.
        const BAT_NAME: [&str; 4] = ["BAT0", "BAT1", "BATT", "BATC"];
        for bat_name in &BAT_NAME {
            let bat_path = Path::new("/sys/class/power_supply").join(bat_name);
            if fs::metadata(&bat_path).is_ok() {
                return Ok(Self { bat_path });
            }
        }
        Err(Error::msg("Battery not found".to_owned()))
    }

    /// Write to a file with sudo. Equivalent to:
    /// ```sh
    /// echo $2 | sudo tee $1 > /dev/null
    /// ```
    fn write_protected<P: AsRef<Path>, C: AsRef<OsStr>>(path: P, contents: C) -> Result<()> {
        let echo = process::Command::new("echo")
            .arg(contents)
            .stdout(Stdio::piped())
            .spawn()?;
        process::Command::new("sudo")
            .arg("tee")
            .arg(path.as_ref().as_os_str())
            .stdin(Stdio::from(
                echo.stdout
                    .ok_or("No piped input from echo")
                    .map_err(Error::msg)?,
            ))
            .stdout(Stdio::null())
            .spawn()?
            .wait()?;
        Ok(())
    }

    fn print_changed_limit(old_limit: &Percent, new_limit: &Percent) {
        println!("🔋{old_limit} -> 🔋{new_limit}");
    }

    fn charge_control_threshold_path(&self) -> PathBuf {
        self.bat_path.join("charge_control_end_threshold")
    }

    fn get_value(&self) -> Result<Percent> {
        fs::read_to_string(self.charge_control_threshold_path())
            .context(format!(
                "Failed to read from {}",
                self.charge_control_threshold_path().display()
            ))?
            .trim()
            .parse::<Percent>()
            .map_err(|e| Error::msg(format!("Failed to parse battery limit: {e}")))
    }

    fn set_value(&self, limit: &Percent) -> Result<()> {
        Self::write_protected(self.charge_control_threshold_path(), limit.to_string())
    }

    fn set(&self, limit: &Percent, persist: bool) -> Result<()> {
        let old_limit = self.get_value()?;
        self.set_value(limit)?;
        Self::print_changed_limit(&old_limit, limit);

        if !persist {
            return Ok(());
        }

        println!("Creating systemd service");

        let mut linux_service: LinuxService =
            serde_ini::from_str(include_str!("../battery-charge-threshold.service")).unwrap();

        linux_service.service.exec_start = format!(
            "/bin/bash -c 'echo {} > {}'",
            limit,
            self.charge_control_threshold_path().display()
        );
        let service_contents = serde_ini::to_string(&linux_service)?;

        Self::write_protected(BatteryLimiter::SERVICE_PATH, service_contents)?;

        process::Command::new("sudo")
            .args(
                const_format::formatcp!("systemctl enable {}", BatteryLimiter::SERVICE_FILENAME)
                    .split(' '),
            )
            .spawn()?
            .wait()?;

        Ok(())
    }

    fn get_persisted(&self) -> Option<Percent> {
        let persisted_service: LinuxService =
            serde_ini::from_str(&fs::read_to_string(Self::SERVICE_PATH).ok()?).ok()?;
        let re = Regex::new(r"/bin/bash -c 'echo \b(\d+)\b > /sys/class/power_supply/BAT0/charge_control_end_threshold'").unwrap();
        re.captures(&persisted_service.service.exec_start)?
            .get(1)?
            .as_str()
            .parse()
            .ok()
    }

    fn get(&self) -> Result<()> {
        let current_limit = self.get_value()?;
        let persisted_limit = self.get_persisted();
        println!("current: 🔋{current_limit}");
        println!(
            "persisted: {}",
            if let Some(persisted_limit) = persisted_limit {
                format!("🔋{persisted_limit}")
            } else {
                "Not set".to_owned()
            }
        );

        Ok(())
    }

    fn clean(&self) -> Result<()> {
        let old_limit = self.get_value()?;
        self.set_value(&Percent(100))?;
        Self::print_changed_limit(&old_limit, &Percent(100));

        if fs::metadata(BatteryLimiter::SERVICE_PATH).is_ok() {
            println!("Removing systemd service");
            process::Command::new("sudo")
                .arg("rm")
                .arg(BatteryLimiter::SERVICE_PATH)
                .spawn()?
                .wait()?;
        }

        Ok(())
    }

    fn info(&self, mode: InfoMode, selected_fields: Option<Vec<InfoField>>) {
        let is_filtered = selected_fields.is_some();
        let fields = selected_fields.unwrap_or_else(|| InfoField::ALL.to_vec());

        let pad_size = fields
            .iter()
            .map(|field| field.file_name().len())
            .max()
            .unwrap_or(0);
        let info_string = fields
            .into_iter()
            .filter_map(|field| {
                fs::read_to_string(self.bat_path.join(field.file_name()))
                    .ok()
                    .map(|value| (field, value.trim().to_owned()))
            })
            .map(|(field, value)| {
                let value = mode.format_value(field, &value);
                let file = field.file_name();
                format!("{file:<pad_size$} {value}")
            })
            .collect::<Vec<_>>()
            .join("\n");

        if is_filtered {
            if !info_string.is_empty() {
                println!("{info_string}");
            }
        } else {
            let info_string = format!("Path: {}\n{info_string}", self.bat_path.display());
            println!("{info_string}");
        }
    }
}

fn generate_completions(shell: Shell) -> Result<String> {
    let shells = Shells::builtins();
    let completer = shells
        .completer(&shell.to_string().to_lowercase())
        .expect("all clap_complete shells are supported");
    let mut buf = Vec::new();
    completer.write_registration(
        "COMPLETE",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_NAME"),
        &mut buf,
    )?;
    Ok(String::from_utf8(buf)?)
}

fn main() -> Result<()> {
    CompleteEnv::with_factory(Cli::command).complete();

    let args = Cli::parse();

    match args.command {
        Command::Set { persist, value } => {
            BatteryLimiter::new()?.set(&value, persist)?;
        }
        Command::Get => {
            BatteryLimiter::new()?.get()?;
        }
        Command::Clean => {
            BatteryLimiter::new()?.clean()?;
        }
        Command::Info { mode, fields } => BatteryLimiter::new()?.info(mode, fields),
        Command::Completions { shell } => {
            print!("{}", generate_completions(shell)?);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::linux_service::LinuxService;
    use clap::ValueEnum;

    #[test]
    fn info_field_names_match_completion_values() {
        for field in crate::InfoField::ALL {
            assert_eq!(
                field.to_possible_value().unwrap().get_name(),
                field.file_name()
            );
        }
    }

    #[test]
    fn service() {
        let service: Result<LinuxService, _> =
            serde_ini::from_str(include_str!("../battery-charge-threshold.service"));
        assert!(service.is_ok());
    }

    #[test]
    fn groups_digits() {
        assert_eq!(crate::group_digits("0", ","), "0");
        assert_eq!(crate::group_digits("100", ","), "100");
        assert_eq!(crate::group_digits("1000", ","), "1,000");
        assert_eq!(crate::group_digits("10000", ","), "10,000");
        assert_eq!(crate::group_digits("95320000", ","), "95,320,000");
        assert_eq!(crate::group_digits("-1000000", "."), "-1.000.000");
        assert_eq!(crate::group_digits("10000", ""), "10000");
        assert_eq!(crate::group_digits("Charging", ","), "Charging");
        assert_eq!(crate::group_digits("5B10W13958", ","), "5B10W13958");
    }

    #[test]
    fn dynamic_completion_handles_comma_separated_fields() {
        use crate::Cli;
        use clap::CommandFactory;
        use clap_complete::engine::complete;

        for (flag, expected) in [
            ("--fields=manufacturer,al", "--fields=manufacturer,alarm"),
            ("-f=type,pres", "-f=type,present"),
        ] {
            let candidates = complete(
                &mut Cli::command(),
                vec!["batterrier".into(), "info".into(), flag.into()],
                2,
                None,
            )
            .unwrap();
            let values = candidates
                .iter()
                .map(|c| c.get_value().to_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(values, vec![expected], "failed for {flag}");
        }
    }

    #[test]
    fn generates_dynamic_completion_registration() {
        use crate::generate_completions;
        use clap_complete::Shell;

        for shell in [
            Shell::Bash,
            Shell::Elvish,
            Shell::Fish,
            Shell::PowerShell,
            Shell::Zsh,
        ] {
            let script = generate_completions(shell).unwrap();
            assert!(script.contains("COMPLETE"), "missing for {shell}");
        }
    }

    #[test]
    fn parses_info_fields_in_order() {
        use crate::{Cli, Command, InfoField};
        use clap::Parser;

        let cli =
            Cli::try_parse_from(["batterrier", "info", "--fields=type,present,power_now"]).unwrap();

        let Command::Info { fields, .. } = cli.command else {
            panic!("expected info command");
        };
        assert_eq!(
            fields.unwrap(),
            vec![InfoField::Type, InfoField::Present, InfoField::PowerNow]
        );
        assert!(Cli::try_parse_from(["batterrier", "info", "--query=type"]).is_err());
        assert!(Cli::try_parse_from(["batterrier", "info", "--fields=unknown"]).is_err());
    }

    #[test]
    fn formats_info_modes() {
        use crate::{InfoField, InfoMode};

        assert_eq!(
            InfoMode::Plain.format_value(InfoField::EnergyFull, "95320000"),
            "95320000"
        );
        assert_eq!(
            InfoMode::Comma.format_value(InfoField::EnergyFull, "95320000"),
            "95,320,000"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::EnergyFull, "95320000"),
            "95.32 Wh"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::EnergyNow, "35000000"),
            "35 Wh"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::PowerNow, "69292000"),
            "69.29 W"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::VoltageNow, "12114000"),
            "12.11 V"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::Capacity, "37"),
            "37%"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::CycleCount, "395"),
            "395 cycles"
        );
        assert_eq!(
            InfoMode::Human.format_value(InfoField::Status, "Charging"),
            "Charging"
        );
    }

    #[test]
    fn info_field_names() {
        use crate::InfoField;

        assert_eq!(
            InfoField::VoltageMinDesign.file_name(),
            "voltage_min_design"
        );
        assert_eq!(
            InfoField::ChargeControlEndThreshold.file_name(),
            "charge_control_end_threshold"
        );
        assert_eq!(InfoField::ALL[0], InfoField::Manufacturer);
        assert_eq!(InfoField::ALL.last(), Some(&InfoField::Alarm));
    }
}
