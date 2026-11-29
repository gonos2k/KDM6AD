//! Runtime tape for first-order differentiation of executed numerical branches.

use std::cell::RefCell;
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Sub};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Precision {
    F32,
    F64,
}

impl Precision {
    fn round(self, x: f64) -> f64 {
        match self {
            Self::F32 => (x as f32) as f64,
            Self::F64 => x,
        }
    }

    fn add(self, a: f64, b: f64) -> f64 {
        self.round(a + b)
    }

    fn sub(self, a: f64, b: f64) -> f64 {
        self.round(a - b)
    }

    fn mul(self, a: f64, b: f64) -> f64 {
        self.round(a * b)
    }

    fn div(self, a: f64, b: f64) -> f64 {
        match self {
            Self::F32 => ((a as f32) / (b as f32)) as f64,
            Self::F64 => a / b,
        }
    }

    fn unary(self, x: f64, single: fn(f32) -> f32, double: fn(f64) -> f64) -> f64 {
        match self {
            Self::F32 => single(x as f32) as f64,
            Self::F64 => double(x),
        }
    }

    fn pow(self, a: f64, b: f64) -> f64 {
        match self {
            Self::F32 => (a as f32).powf(b as f32) as f64,
            Self::F64 => a.powf(b),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphMode {
    Record,
    ValueOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphError {
    ForeignValue,
    ValueOnly,
    SeedIsNotInput,
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ForeignValue => "value belongs to another tape",
            Self::ValueOnly => "the tape was created in value-only mode",
            Self::SeedIsNotInput => "JVP directions must seed tape inputs",
        })
    }
}

impl std::error::Error for GraphError {}

#[derive(Clone, Copy)]
struct Edge {
    parent: usize,
    derivative: f64,
}

enum Parents {
    Inline { edges: [Edge; 2], len: usize },
    External(Box<[Edge]>),
}

impl Parents {
    fn inline(edges: [Option<Edge>; 2]) -> Self {
        let mut packed = [Edge {
            parent: 0,
            derivative: 0.,
        }; 2];
        let mut len = 0;
        for edge in edges.into_iter().flatten() {
            packed[len] = edge;
            len += 1;
        }
        Self::Inline { edges: packed, len }
    }

    fn edges(&self) -> &[Edge] {
        match self {
            Self::Inline { edges, len } => &edges[..*len],
            Self::External(edges) => edges,
        }
    }
}

struct Node {
    parents: Parents,
    input: bool,
}

/// Owns arithmetic policy and, optionally, a topologically ordered dynamic graph.
/// Variables borrow their tape. Releasing a tape releases its complete graph.
pub struct Tape {
    precision: Precision,
    mode: GraphMode,
    nodes: RefCell<Vec<Node>>,
}

impl Tape {
    pub fn new(precision: Precision) -> Self {
        Self::with_mode(precision, GraphMode::Record)
    }

    pub fn with_mode(precision: Precision, mode: GraphMode) -> Self {
        Self {
            precision,
            mode,
            nodes: RefCell::new(Vec::new()),
        }
    }

    pub fn precision(&self) -> Precision {
        self.precision
    }

    pub fn mode(&self) -> GraphMode {
        self.mode
    }

    pub fn node_count(&self) -> usize {
        self.nodes.borrow().len()
    }

    pub fn owns(&self, v: Var<'_>) -> bool {
        std::ptr::eq(self, v.tape)
    }

    pub fn constant(&self, value: f64) -> Var<'_> {
        self.make_var(value, None)
    }

    pub fn input(&self, value: f64) -> Var<'_> {
        let node = if self.mode == GraphMode::Record {
            Some(self.push(Node {
                parents: Parents::inline([None; 2]),
                input: true,
            }))
        } else {
            None
        };
        self.make_var(value, node)
    }

    fn make_var(&self, value: f64, node: Option<usize>) -> Var<'_> {
        Var {
            value: self.precision.round(value),
            node,
            tape: self,
        }
    }

    fn push(&self, node: Node) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        let index = nodes.len();
        nodes.push(node);
        index
    }

    fn record<'g>(
        &'g self,
        value: f64,
        left: (Var<'g>, f64),
        right: Option<(Var<'g>, f64)>,
    ) -> Var<'g> {
        let edge = |(v, derivative): (Var<'g>, f64)| {
            assert!(self.owns(v), "operation crosses dynamic tapes");
            v.node.map(|parent| Edge {
                parent,
                derivative: self.precision.round(derivative),
            })
        };
        let parents = Parents::inline([edge(left), right.and_then(edge)]);
        let index = if !parents.edges().is_empty() {
            Some(self.push(Node {
                parents,
                input: false,
            }))
        } else {
            None
        };
        self.make_var(value, index)
    }

    /// Bind an externally computed primal and its exact local first-order
    /// partials to this tape. This represents one linearization point.
    pub fn linearized_output<'g>(
        &'g self,
        primal: f64,
        partials: &[(Var<'g>, f64)],
    ) -> Result<Var<'g>, GraphError> {
        if partials.iter().any(|&(v, _)| !self.owns(v)) {
            return Err(GraphError::ForeignValue);
        }
        let edges: Vec<_> = partials
            .iter()
            .filter(|(_, derivative)| *derivative != 0.)
            .filter_map(|&(v, derivative)| {
                v.node.map(|parent| Edge {
                    parent,
                    derivative: self.precision.round(derivative),
                })
            })
            .collect();
        let node = if edges.is_empty() {
            None
        } else {
            Some(self.push(Node {
                parents: Parents::External(edges.into_boxed_slice()),
                input: false,
            }))
        };
        Ok(self.make_var(primal, node))
    }

    fn validate_nodes(
        &self,
        seeds: &[(Var<'_>, f64)],
        requested: &[Var<'_>],
    ) -> Result<(), GraphError> {
        if self.mode != GraphMode::Record {
            return Err(GraphError::ValueOnly);
        }
        if seeds.iter().any(|&(v, _)| !self.owns(v)) || requested.iter().any(|&v| !self.owns(v)) {
            return Err(GraphError::ForeignValue);
        }
        Ok(())
    }

    /// Push input directions through the executed graph. Unseeded inputs have zero directions.
    pub fn jvp(
        &self,
        input_directions: &[(Var<'_>, f64)],
        outputs: &[Var<'_>],
    ) -> Result<Vec<f64>, GraphError> {
        self.validate_nodes(input_directions, outputs)?;
        let nodes = self.nodes.borrow();
        let mut tangent = vec![0.; nodes.len()];
        let p = self.precision;
        for &(variable, seed) in input_directions {
            let idx = variable.node.ok_or(GraphError::SeedIsNotInput)?;
            if !nodes[idx].input {
                return Err(GraphError::SeedIsNotInput);
            }
            tangent[idx] = p.add(tangent[idx], p.round(seed));
        }
        for (i, node) in nodes.iter().enumerate() {
            for edge in node.parents.edges() {
                let dot = tangent[edge.parent];
                if dot != 0. && edge.derivative != 0. {
                    tangent[i] = p.add(tangent[i], p.mul(dot, edge.derivative));
                }
            }
        }
        Ok(outputs
            .iter()
            .map(|v| v.node.map_or(0., |i| tangent[i]))
            .collect())
    }

    /// Pull output cotangents back to requested graph variables. The tape is reusable.
    pub fn vjp(
        &self,
        output_cotangents: &[(Var<'_>, f64)],
        inputs: &[Var<'_>],
    ) -> Result<Vec<f64>, GraphError> {
        self.validate_nodes(output_cotangents, inputs)?;
        let nodes = self.nodes.borrow();
        let mut adjoint = vec![0.; nodes.len()];
        let p = self.precision;
        for &(v, seed) in output_cotangents {
            if let Some(i) = v.node {
                adjoint[i] = p.add(adjoint[i], p.round(seed));
            }
        }
        for (i, node) in nodes.iter().enumerate().rev() {
            let bar = adjoint[i];
            if bar != 0. {
                for edge in node
                    .parents
                    .edges()
                    .iter()
                    .filter(|edge| edge.derivative != 0.)
                {
                    adjoint[edge.parent] = p.add(adjoint[edge.parent], p.mul(bar, edge.derivative));
                }
            }
        }
        Ok(inputs
            .iter()
            .map(|v| v.node.map_or(0., |i| adjoint[i]))
            .collect())
    }
}

#[derive(Clone, Copy)]
pub struct Var<'g> {
    value: f64,
    node: Option<usize>,
    tape: &'g Tape,
}

impl fmt::Debug for Var<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Var")
            .field("value", &self.value)
            .field("node", &self.node)
            .finish()
    }
}

impl<'g> Var<'g> {
    pub fn value(self) -> f64 {
        self.value
    }

    pub fn precision(self) -> Precision {
        self.tape.precision
    }

    pub fn constant(self, value: f64) -> Self {
        self.tape.constant(value)
    }

    fn unary(self, value: f64, slope: f64) -> Self {
        self.tape.record(value, (self, slope), None)
    }

    fn binary(self, other: Self, value: f64, lhs_slope: f64, rhs_slope: f64) -> Self {
        self.tape
            .record(value, (self, lhs_slope), Some((other, rhs_slope)))
    }

    pub fn exp(self) -> Self {
        let out = self.precision().unary(self.value, f32::exp, f64::exp);
        self.unary(out, out)
    }

    pub fn ln(self) -> Self {
        let p = self.precision();
        self.unary(p.unary(self.value, f32::ln, f64::ln), p.div(1., self.value))
    }

    pub fn log(self) -> Self {
        self.ln()
    }

    pub fn sqrt(self) -> Self {
        let p = self.precision();
        let out = p.unary(self.value, f32::sqrt, f64::sqrt);
        self.unary(out, p.div(0.5, out))
    }

    pub fn abs(self) -> Self {
        let slope = if self.value == 0. {
            0.
        } else {
            self.value.signum()
        };
        self.unary(self.value.abs(), slope)
    }

    pub fn powf(self, exponent: f64) -> Self {
        let p = self.precision();
        let exponent = p.round(exponent);
        let out = p.pow(self.value, exponent);
        let slope = if exponent == 0. {
            0.
        } else {
            p.mul(exponent, p.pow(self.value, p.sub(exponent, 1.)))
        };
        self.unary(out, slope)
    }

    pub fn pow(self, exponent: Self) -> Self {
        let p = self.precision();
        let x = self.value;
        let n = exponent.value;
        let out = p.pow(x, n);
        let base_slope = if n == 0. {
            0.
        } else {
            p.mul(n, p.pow(x, p.sub(n, 1.)))
        };
        let exponent_slope = if x == 0. && n > 0. {
            0.
        } else {
            p.mul(out, p.unary(x, f32::ln, f64::ln))
        };
        self.binary(exponent, out, base_slope, exponent_slope)
    }

    pub fn clamp(self, low: f64, high: f64) -> Self {
        let p = self.precision();
        let (lo, hi) = (p.round(low), p.round(high));
        self.unary(
            self.value.clamp(lo, hi),
            f64::from((lo..=hi).contains(&self.value)),
        )
    }

    pub fn min(self, other: Self) -> Self {
        self.extremum(other, false)
    }

    pub fn max(self, other: Self) -> Self {
        self.extremum(other, true)
    }

    pub fn minf(self, other: f64) -> Self {
        self.clamp(f64::NEG_INFINITY, other)
    }

    pub fn maxf(self, other: f64) -> Self {
        self.clamp(other, f64::INFINITY)
    }

    fn extremum(self, other: Self, maximum: bool) -> Self {
        let (a, b) = (self.value, other.value);
        if a.is_nan() || b.is_nan() {
            return self.binary(other, f64::NAN, f64::NAN, f64::NAN);
        }
        if a == b {
            self.binary(other, a, 0.5, 0.5)
        } else if (a > b) == maximum {
            self.binary(other, a, 1., 0.)
        } else {
            self.binary(other, b, 0., 1.)
        }
    }
}

macro_rules! binary_operator {
    ($trait:ident, $method:ident, $primal:ident, $left:expr, $right:expr) => {
        impl<'g> $trait for Var<'g> {
            type Output = Self;

            fn $method(self, other: Self) -> Self {
                let p = self.precision();
                self.binary(
                    other,
                    p.$primal(self.value, other.value),
                    ($left)(p, self.value, other.value),
                    ($right)(p, self.value, other.value),
                )
            }
        }

        impl<'g> $trait<f64> for Var<'g> {
            type Output = Self;

            fn $method(self, other: f64) -> Self {
                self.$method(self.constant(other))
            }
        }

        impl<'g> $trait<Var<'g>> for f64 {
            type Output = Var<'g>;

            fn $method(self, other: Var<'g>) -> Var<'g> {
                other.constant(self).$method(other)
            }
        }
    };
}

binary_operator!(Add, add, add, |_, _, _| 1., |_, _, _| 1.);
binary_operator!(Sub, sub, sub, |_, _, _| 1., |_, _, _| -1.);
binary_operator!(Mul, mul, mul, |_, _, b| b, |_, a, _| a);
binary_operator!(
    Div,
    div,
    div,
    |p: Precision, _, b| p.div(1., b),
    |p: Precision, a, b| -p.div(p.div(a, b), b)
);

impl Neg for Var<'_> {
    type Output = Self;

    fn neg(self) -> Self {
        self.unary(-self.value, -1.)
    }
}
