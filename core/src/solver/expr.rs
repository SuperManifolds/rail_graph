//! Linear expressions over the solver's own variables, and the program of
//! rows (each `expression >= 0`) the MIP is built from.

/// Index of a variable in [`Program::vars`].
pub(super) type VarId = usize;

/// Bounds, cost, kind and starting value of one variable.
#[derive(Debug, Clone)]
pub(super) struct VarSpec {
    pub lower: f64,
    /// `None` for no upper bound.
    pub upper: Option<f64>,
    pub integer: bool,
    /// Objective coefficient (the objective is minimised).
    pub cost: f64,
    /// Value in the starting solution handed to the solver.
    pub initial: f64,
}

impl VarSpec {
    pub fn integer(lower: f64, upper: f64, cost: f64) -> Self {
        Self {
            lower,
            upper: Some(upper),
            integer: true,
            cost,
            initial: 0.0,
        }
    }

    /// A continuous variable in `[lower, upper]` starting at `initial`.
    pub fn continuous(lower: f64, upper: f64, initial: f64) -> Self {
        Self {
            lower,
            upper: Some(upper),
            integer: false,
            cost: 0.0,
            initial,
        }
    }

    pub fn non_negative(cost: f64) -> Self {
        Self {
            lower: 0.0,
            upper: None,
            integer: false,
            cost,
            initial: 0.0,
        }
    }
}

/// `constant + sum(coefficient * variable)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct LinExpr {
    pub constant: f64,
    pub terms: Vec<(VarId, f64)>,
}

impl LinExpr {
    pub fn constant(value: f64) -> Self {
        Self {
            constant: value,
            terms: Vec::new(),
        }
    }

    pub fn var(id: VarId) -> Self {
        Self {
            constant: 0.0,
            terms: vec![(id, 1.0)],
        }
    }

    /// Add `coefficient * var`, merging with an existing term.
    pub fn add_term(&mut self, var: VarId, coefficient: f64) {
        if let Some(term) = self.terms.iter_mut().find(|(id, _)| *id == var) {
            term.1 += coefficient;
            return;
        }
        self.terms.push((var, coefficient));
    }

    pub fn plus(&self, other: &Self) -> Self {
        let mut sum = self.clone();
        sum.constant += other.constant;
        for &(var, coefficient) in &other.terms {
            sum.add_term(var, coefficient);
        }
        sum
    }

    pub fn minus(&self, other: &Self) -> Self {
        self.plus(&other.scaled(-1.0))
    }

    pub fn scaled(&self, factor: f64) -> Self {
        Self {
            constant: self.constant * factor,
            terms: self.terms.iter().map(|&(v, c)| (v, c * factor)).collect(),
        }
    }

    pub fn shifted(&self, amount: f64) -> Self {
        Self {
            constant: self.constant + amount,
            terms: self.terms.clone(),
        }
    }

    /// The point `fraction` of the way from `self` to `end`.
    pub fn towards(&self, end: &Self, fraction: f64) -> Self {
        self.plus(&end.minus(self).scaled(fraction))
    }

    pub fn has_vars(&self) -> bool {
        self.terms.iter().any(|&(_, c)| c != 0.0)
    }

    pub fn eval(&self, values: &[f64]) -> f64 {
        self.terms
            .iter()
            .fold(self.constant, |sum, &(var, c)| sum + c * values[var])
    }

    /// The value at every variable's starting value.
    pub fn eval_initial(&self, vars: &[VarSpec]) -> f64 {
        self.terms
            .iter()
            .fold(self.constant, |sum, &(var, c)| sum + c * vars[var].initial)
    }

    /// Smallest and largest value over the variables' bounds. An unbounded
    /// variable makes that side infinite.
    pub fn range(&self, vars: &[VarSpec]) -> (f64, f64) {
        self.terms
            .iter()
            .fold((self.constant, self.constant), |(low, high), &(var, c)| {
                let spec = &vars[var];
                let upper = spec.upper.unwrap_or(f64::INFINITY);
                let (a, b) = (c * spec.lower, c * upper);
                (low + a.min(b), high + a.max(b))
            })
    }
}

/// Variables and rows of the MIP. Every row reads `expression >= 0`, every
/// equality `expression == 0`.
#[derive(Debug, Default)]
pub(super) struct Program {
    pub vars: Vec<VarSpec>,
    pub rows: Vec<LinExpr>,
    pub equalities: Vec<LinExpr>,
}

impl Program {
    pub fn add_var(&mut self, spec: VarSpec) -> VarId {
        self.vars.push(spec);
        self.vars.len() - 1
    }

    /// Require `expression >= 0`.
    pub fn require(&mut self, expression: LinExpr) {
        self.rows.push(expression);
    }

    /// Require `expression == 0`.
    pub fn require_zero(&mut self, expression: LinExpr) {
        self.equalities.push(expression);
    }

    /// The starting values of every variable.
    pub fn initial_values(&self) -> Vec<f64> {
        self.vars.iter().map(|spec| spec.initial).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions_merge_terms_and_evaluate() {
        let mut program = Program::default();
        let a = program.add_var(VarSpec::integer(-5.0, 5.0, 0.0));
        let b = program.add_var(VarSpec::non_negative(1.0));
        let x = LinExpr::var(a).shifted(10.0);
        let y = LinExpr::var(a).scaled(2.0).plus(&LinExpr::var(b));
        let sum = x.plus(&y);
        assert_eq!(sum.terms, vec![(a, 3.0), (b, 1.0)]);
        assert_eq!(sum.eval(&[2.0, 4.0]), 20.0);
        assert!(!x.minus(&x).has_vars());
        let (low, high) = sum.range(&program.vars);
        assert_eq!(low, -5.0);
        assert!(high.is_infinite());
        assert_eq!(x.towards(&x.shifted(10.0), 0.25).constant, 12.5);
    }
}
