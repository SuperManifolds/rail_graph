//! Solve a [`Program`] with `HiGHS` through `good_lp`.

use good_lp::highs;
use good_lp::{
    variable, Expression, ProblemVariables, Solution, SolutionStatus, SolverModel, Variable,
    WithInitialSolution,
};

use super::expr::{LinExpr, Program, VarSpec};
use super::SolveError;

/// The solver's answer.
#[derive(Debug, Clone)]
pub(super) struct Outcome {
    /// One value per program variable.
    pub values: Vec<f64>,
    /// The solver proved the answer optimal (within its default gap).
    pub proven: bool,
}

fn definition(spec: &VarSpec) -> good_lp::VariableDefinition {
    let mut definition = variable().min(spec.lower);
    if let Some(upper) = spec.upper {
        definition = definition.max(upper);
    }
    if spec.integer {
        definition = definition.integer();
    }
    definition
}

fn expression(row: &LinExpr, vars: &[Variable]) -> Expression {
    let mut sum = Expression::from(row.constant);
    for &(var, coefficient) in &row.terms {
        sum.add_mul(coefficient, vars[var]);
    }
    sum
}

/// Minimise the program's costs subject to its rows, from its starting
/// values, for at most `time_limit_s` seconds.
///
/// # Errors
/// `Solver` when `HiGHS` finds no solution.
pub(super) fn solve(program: &Program, time_limit_s: f64) -> Result<Outcome, SolveError> {
    let mut problem = ProblemVariables::new();
    let vars: Vec<Variable> = program
        .vars
        .iter()
        .map(|spec| problem.add(definition(spec)))
        .collect();
    let mut objective = Expression::from(0.0);
    for (spec, &var) in program.vars.iter().zip(&vars) {
        if spec.cost != 0.0 {
            objective.add_mul(spec.cost, var);
        }
    }
    let start: Vec<(Variable, f64)> = vars.iter().copied().zip(program.initial_values()).collect();
    let mut model = problem
        .minimise(objective)
        .using(highs)
        .set_time_limit(time_limit_s)
        .with_initial_solution(start);
    for row in &program.rows {
        model = model.with(expression(row, &vars).geq(Expression::from(0.0)));
    }
    for equality in &program.equalities {
        model = model.with(expression(equality, &vars).eq(Expression::from(0.0)));
    }
    let solution = model
        .solve()
        .map_err(|e| SolveError::Solver(e.to_string()))?;
    let proven = matches!(
        solution.status(),
        SolutionStatus::Optimal | SolutionStatus::GapLimit
    );
    Ok(Outcome {
        values: vars.iter().map(|&var| solution.value(var)).collect(),
        proven,
    })
}
