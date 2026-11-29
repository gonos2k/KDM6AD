//! Scalar state and named process-rate fields at the KDM6 coordinator boundary.
use crate::autodiff::{Tape, Var};

#[derive(Clone, Copy, Debug)]
pub struct Layer<'g> {
    pub t: Var<'g>,
    pub qv: Var<'g>,
    pub qc: Var<'g>,
    pub qr: Var<'g>,
    pub qi: Var<'g>,
    pub qs: Var<'g>,
    pub qg: Var<'g>,
    pub nccn: Var<'g>,
    pub nc: Var<'g>,
    pub ni: Var<'g>,
    pub nr: Var<'g>,
    pub bg: Var<'g>,
}

macro_rules! rate_fields {
    ($($name:ident),*) => {
        /// Coordinator process values, in kg/kg/s or number concentration/s.
        #[derive(Clone, Copy, Debug)]
        pub struct Rates<'g> {
            $(pub $name: Var<'g>,)*
            pub ice_complete_sublim: bool,
            pub rain_complete_evap: bool,
        }

        impl<'g> Rates<'g> {
            pub fn zero(tape: &'g Tape) -> Self {
                Self {
                    $($name: tape.constant(0.),)*
                    ice_complete_sublim: false,
                    rain_complete_evap: false,
                }
            }
        }
    }
}

rate_fields!(
    praut, pracw, prevp, nraut, nccol, nracw, nrcol, paacw_adj, piacw, pmulcs, pmulcg, psaut,
    pinud, pidep, praci, psaci, pgaci, pmulrs, pmulrg, piacr, psacr_adj, pgacr_adj, psdep, pracs,
    pgdep, naacw, niacw, nraci, nsaci, ngaci, niacr, nsaut, ninud, nmulcs, nmulcg, nmulrs, nmulrg,
    nsacr, ngacr, psevp, pgevp, pseml, pgeml, nseml, ngeml
);
