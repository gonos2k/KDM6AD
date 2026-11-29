use kdm6ad::autodiff::{GraphMode, Precision, Tape, Var};
use kdm6ad::layout::{FORCING_FIELDS, STATE_FIELDS};
use kdm6ad::runtime::{kdm6_step, Options};
use kdm6ad::sedimentation::NumberCoordinate;
use kdm6ad::stages::{Fields, SedimentationPolicy};
use std::env;
use std::fs;
use std::process::ExitCode;

const DEMO: &str = "295 0.0145 0.00015 0.0002 0 0 0 6e8 1e8 0 3e4 0 1.15 0.98 95000 180\n\
                    292 0.0065 0.00003 0.0004 0.00008 0.00003 0.00006 5e8 7e7 5e4 5e4 2e-7 0.97 0.92 79000 230\n\
                    289 0.002 0 0.00004 0.00012 0.00008 0 4e8 0 8e4 1e4 0 0.78 0.86 65000 270";

#[derive(Clone, Copy, Eq, PartialEq)]
enum Method {
    Value,
    Jvp,
    Vjp,
}

fn run() -> Result<(), String> {
    let mut precision = Precision::F64;
    let mut method = Method::Value;
    let mut dt: f64 = 20.;
    let mut input = DEMO.to_owned();
    let mut seed = None;
    let mut coordinate = NumberCoordinate::PerVolume;
    let mut sedimentation = SedimentationPolicy::Legacy;
    let mut land = None;
    let mut ncmin_land = 0.;
    let mut ncmin_sea = 0.;
    let mut args = env::args().skip(1);
    while let Some(key) = args.next() {
        if key == "--help" || key == "-h" {
            println!(
                "kdm6ad-rust [--precision f32|f64] [--mode value|jvp|vjp] [--dt SEC]\n  \
                 [--input FILE] [--seed FILE] [--sedimentation legacy|paired] [--number-coordinate volume|dry-mass] [--surface land|sea] [--ncmin-land N] [--ncmin-sea N]\n\n\
                 Runs the standalone KDM6 column with optional JVP or VJP.\n\
                 Input is one bottom-first level per line, with 12 state and 4 forcing fields:\n  \
                 {} {}\n\
                 In derivative modes the seed file contains FIELD LEVEL WEIGHT, with 1-based levels.\n\
                 JVP seeds can name state or forcing fields. VJP seeds can name output state fields\n\
                 or total_export at level 1. With no input this runs a built-in three-layer example.",
                STATE_FIELDS.join(" "),
                FORCING_FIELDS.join(" "),
            );
            return Ok(());
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {key}"))?;
        match key.as_str() {
            "--precision" => {
                precision = match value.as_str() {
                    "f32" => Precision::F32,
                    "f64" => Precision::F64,
                    _ => return Err("precision must be f32 or f64".into()),
                }
            }
            "--mode" => {
                method = match value.as_str() {
                    "value" => Method::Value,
                    "jvp" => Method::Jvp,
                    "vjp" => Method::Vjp,
                    _ => return Err("mode must be value, jvp or vjp".into()),
                }
            }
            "--dt" => dt = value.parse().map_err(|_| "dt must be numeric")?,
            "--input" => {
                input = fs::read_to_string(&value).map_err(|e| format!("input {value}: {e}"))?
            }
            "--seed" => {
                seed = Some(fs::read_to_string(&value).map_err(|e| format!("seed {value}: {e}"))?)
            }
            "--surface" => {
                land = Some(match value.as_str() {
                    "land" => true,
                    "sea" => false,
                    _ => return Err("surface must be land or sea".into()),
                });
            }
            "--ncmin-land" => ncmin_land = value.parse().map_err(|_| "invalid land ncmin")?,
            "--ncmin-sea" => ncmin_sea = value.parse().map_err(|_| "invalid sea ncmin")?,
            "--sedimentation" => {
                sedimentation = match value.as_str() {
                    "legacy" => SedimentationPolicy::Legacy,
                    "paired" => SedimentationPolicy::ConservativeNormalized,
                    _ => return Err("sedimentation must be legacy or paired".into()),
                }
            }
            "--number-coordinate" => {
                coordinate = match value.as_str() {
                    "volume" => NumberCoordinate::PerVolume,
                    "dry-mass" => NumberCoordinate::PerDryMass,
                    _ => return Err("number coordinate must be volume or dry-mass".into()),
                }
            }
            _ => return Err(format!("unknown argument {key}")),
        }
    }
    if method == Method::Value && seed.is_some() {
        return Err("seed applies to jvp and vjp modes".into());
    }
    let mode = if method == Method::Value {
        GraphMode::ValueOnly
    } else {
        GraphMode::Record
    };
    let tape = Tape::with_mode(precision, mode);
    let mut state: Fields<12> = std::array::from_fn(|_| Vec::new());
    let mut forcing: Fields<4> = std::array::from_fn(|_| Vec::new());
    for (n, line) in input.lines().enumerate() {
        let text = line.split('#').next().unwrap_or_default();
        if text.trim().is_empty() {
            continue;
        }
        let values = text
            .split_whitespace()
            .map(str::parse::<f64>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| format!("non-numeric value on line {}", n + 1))?;
        if values.len() != 16 {
            return Err(format!("line {} must have 16 values", n + 1));
        }
        for (field, value) in state.iter_mut().chain(forcing.iter_mut()).zip(values) {
            field.push(tape.input(value));
        }
    }
    let result = kdm6_step(
        &tape,
        &state,
        &forcing,
        dt,
        Options {
            sedimentation,
            number_coordinate: coordinate,
            land,
            ncmin_land,
            ncmin_sea,
        },
    )?;
    println!(
        "cloud_intervals={} sedimentation={sedimentation:?}",
        result.cloud_intervals
    );
    let result = result.column;
    println!(
        "precision={precision:?} mode={mode:?} levels={} graph_nodes={}",
        state[0].len(),
        tape.node_count()
    );
    println!("main_fall_steps={} ice_fall_steps={} total_export_kg_m2={:.17e} water_residual_kg_m2={:.17e}",
             result.main_fall_steps, result.ice_fall_steps, result.total_export.value(),
             result.water_residual.value());
    if method == Method::Value {
        print_fields(STATE_FIELDS.into_iter(), &result.state);
        return Ok(());
    }
    let seed = seed.as_deref().unwrap_or(match method {
        Method::Jvp => "th 1 1\n",
        Method::Vjp => "total_export 1 1\n",
        Method::Value => unreachable!(),
    });
    let choose = |name: &str, level: usize| -> Option<Var<'_>> {
        if method == Method::Vjp && name == "total_export" && level == 0 {
            return Some(result.total_export);
        }
        if let Some(i) = STATE_FIELDS.iter().position(|&field| field == name) {
            let selected = if method == Method::Vjp {
                &result.state[i]
            } else {
                &state[i]
            };
            return selected.get(level).copied();
        }
        if method == Method::Jvp {
            let i = FORCING_FIELDS.iter().position(|&field| field == name)?;
            return forcing[i].get(level).copied();
        }
        None
    };
    let seeds = parse_seeds(seed, choose)?;
    let levels = state[0].len();
    let mut outputs: Vec<_> = result.state.iter().flatten().copied().collect();
    outputs.push(result.total_export);
    let inputs: Vec<_> = state.iter().chain(&forcing).flatten().copied().collect();
    let derivative = match method {
        Method::Jvp => tape.jvp(&seeds, &outputs),
        Method::Vjp => tape.vjp(&seeds, &inputs),
        Method::Value => unreachable!(),
    }
    .map_err(|e| e.to_string())?;
    let names: Vec<_> = if method == Method::Jvp {
        STATE_FIELDS.to_vec()
    } else {
        STATE_FIELDS.into_iter().chain(FORCING_FIELDS).collect()
    };
    for (name, values) in names.into_iter().zip(derivative.chunks(levels)) {
        print_values(name, values.iter().copied());
    }
    if method == Method::Jvp {
        print_values("total_export", derivative.last().copied());
    }
    Ok(())
}

fn parse_seeds<'g>(
    text: &str,
    choose: impl Fn(&str, usize) -> Option<Var<'g>>,
) -> Result<Vec<(Var<'g>, f64)>, String> {
    let mut seeds = Vec::new();
    for line in text.lines() {
        let parts: Vec<_> = line
            .split('#')
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        if parts.is_empty() {
            continue;
        }
        let [name, level, weight] = parts.as_slice() else {
            return Err("seed rows must contain FIELD LEVEL WEIGHT".into());
        };
        let level = level
            .parse::<usize>()
            .ok()
            .and_then(|level| level.checked_sub(1))
            .ok_or("seed level must start at 1")?;
        let var =
            choose(name, level).ok_or_else(|| format!("invalid seed field or level: {line}"))?;
        let weight = weight
            .parse::<f64>()
            .map_err(|_| "seed weight must be numeric")?;
        if !weight.is_finite() {
            return Err("seed weight must be finite".into());
        }
        seeds.push((var, weight));
    }
    Ok(seeds)
}

fn print_fields<'g, const N: usize>(
    names: impl Iterator<Item = &'static str>,
    fields: &Fields<'g, N>,
) {
    for (name, field) in names.zip(fields) {
        print_values(name, field.iter().map(|value| value.value()));
    }
}

fn print_values(name: &str, values: impl IntoIterator<Item = f64>) {
    print!("{name}");
    for value in values {
        print!(" {value:.17e}");
    }
    println!();
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kdm6ad-rust: {e}");
            ExitCode::FAILURE
        }
    }
}
