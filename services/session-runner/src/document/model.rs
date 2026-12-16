//! The typed workflow-document model. Instances are produced only by the
//! validation walk in [`super::validate`] (parse-don't-validate): every
//! invariant the format pins — exactly one discriminant per instruction,
//! loop bounds present, `wait` variants complete, expressions parsed — is
//! encoded in these types, so an engine holding a [`Document`] never
//! re-checks document shape.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::expr::Expression;

/// A validated workflow document (format version 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// Format version; always `1` — the version gate rejects everything
    /// else before the model is built.
    pub version: u64,
    /// Identification for logs, events, and the run's outcome payload.
    pub name: String,
    pub description: Option<String>,
    /// Declared run parameters, keyed by name.
    pub parameters: BTreeMap<String, ParameterDecl>,
    /// Advisory run-length estimates for the document's readers —
    /// parsed and validated, enforced by nothing.
    pub estimated_duration: Option<Duration>,
    pub max_duration: Option<Duration>,
    /// How the run reacts to `rp`'s unsafe transition.
    pub on_unsafe: OnUnsafe,
    /// Document-global reactive rules.
    pub triggers: Vec<Trigger>,
    /// The procedure tree.
    pub root: Instruction,
}

/// How a run reacts to `rp`'s unsafe transition when nothing of it was
/// cancelled or refused (design § Safety Behavior). A call `rp` cancels
/// or refuses for safety pauses the run under either.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnUnsafe {
    /// The document's frames need the sky: the run takes the safety
    /// pause at its next safe point, a `wait` cut short, and never
    /// starts while conditions read unsafe.
    #[default]
    Pause,
    /// The document takes darks, bias and panel flats: the run carries
    /// on through the spell.
    Continue,
}

/// A declared run parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterDecl {
    pub ty: ParameterType,
    /// Whether JSON `null` is a value of the parameter as well as its
    /// type's values. A required nullable parameter must still be
    /// supplied: `null` counts as supplied, absence does not.
    pub nullable: bool,
    /// `None` = the parameter is required; `Some` = optional with this
    /// default (`Some(Value::Null)` only for a nullable parameter). A
    /// `duration` default is kept as its humantime string — expressions
    /// read duration parameters as strings (`seconds()` converts).
    pub default: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParameterType {
    String,
    Integer,
    Number,
    Boolean,
    Duration,
    /// An opaque JSON array. v1 declares no element shape — element
    /// errors surface as loud expression errors at run time (typed
    /// element declarations are deferred: design § Limits of format
    /// version 1).
    Array,
}

impl ParameterType {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Duration => "duration",
            Self::Array => "array",
        }
    }
}

/// One instruction node: a discriminant-specific payload plus the common
/// `id` (log label) and `once` (re-entrancy idempotency key) fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Instruction {
    pub id: Option<String>,
    pub once: Option<String>,
    pub kind: InstructionKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InstructionKind {
    Tool(ToolCall),
    Sequence(Vec<Instruction>),
    Repeat(Repeat),
    If {
        condition: Expression,
        then: Vec<Instruction>,
        otherwise: Option<Vec<Instruction>>,
    },
    /// Blackboard writes. Entries are guaranteed non-overlapping (no
    /// entry's path is a prefix of another's), so their write order
    /// cannot matter.
    Set(Vec<SetEntry>),
    Try {
        body: Vec<Instruction>,
        catch: Option<Vec<Instruction>>,
        finally: Option<Vec<Instruction>>,
    },
    Fail {
        message: Expression,
    },
    Wait(Wait),
    Log(Log),
}

/// An MCP tool call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub tool: String,
    pub args: BTreeMap<String, ArgValue>,
    pub retry: Option<Retry>,
}

/// A tool-call argument value: literal JSON by default, or a computed
/// expression wrapped as `{ "$expr": "…" }` in the document.
#[derive(Clone, Debug, PartialEq)]
pub enum ArgValue {
    /// Literal JSON, guaranteed free of nested `$expr` wrappers (the
    /// validator rejects them so a misplaced wrapper cannot silently
    /// travel to the tool as data).
    Literal(Value),
    Expr(Expression),
    /// An object written literally as the argument, at least one of
    /// whose members is an `$expr` wrapper. Its members are `Literal`
    /// or `Expr`, never another `Object`: `$expr` is recognized one
    /// level inside an argument and no deeper.
    Object(BTreeMap<String, Self>),
}

impl ArgValue {
    /// The JSON value sent to the tool, each expression evaluated by
    /// `eval`, which is handed the argument's name — `name.member` for a
    /// member of an object argument.
    ///
    /// # Errors
    ///
    /// The first error `eval` returns.
    pub fn resolve<E>(
        &self,
        name: &str,
        eval: &mut impl FnMut(&str, &Expression) -> Result<Value, E>,
    ) -> Result<Value, E> {
        match self {
            Self::Literal(value) => Ok(value.clone()),
            Self::Expr(expr) => eval(name, expr),
            Self::Object(members) => {
                let mut object = serde_json::Map::new();
                for (member, value) in members {
                    let value = value.resolve(&format!("{name}.{member}"), eval)?;
                    object.insert(member.clone(), value);
                }
                Ok(Value::Object(object))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    /// Total attempts (≥ 1), not retries-after-the-first.
    pub max_attempts: u64,
    /// Fixed delay between attempts.
    pub backoff: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Repeat {
    pub mode: RepeatMode,
    pub body: Vec<Instruction>,
}

/// The loop mode. `until`/`while` structurally require `max_iterations`
/// (unbounded loops are a validation error); `count` may carry one as an
/// extra guard.
#[derive(Clone, Debug, PartialEq)]
pub enum RepeatMode {
    /// Condition checked **after** each pass.
    Until {
        condition: Expression,
        max_iterations: Bound,
    },
    /// Condition checked **before** each pass.
    While {
        condition: Expression,
        max_iterations: Bound,
    },
    Count {
        count: Bound,
        max_iterations: Option<Bound>,
    },
}

/// A loop bound: a literal integer, or an expression evaluated once at
/// loop entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Bound {
    Literal(u64),
    Expr(Expression),
}

/// One `set` entry: the `session.*` path segments after the `session`
/// root, and the value expression.
#[derive(Clone, Debug, PartialEq)]
pub struct SetEntry {
    pub path: Vec<String>,
    pub value: Expression,
}

impl SetEntry {
    /// The document-form key (`session.a.b`), for logs and errors.
    #[must_use]
    pub fn key(&self) -> String {
        let mut key = String::from("session");
        for seg in &self.path {
            key.push('.');
            key.push_str(seg);
        }
        key
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Wait {
    Duration(WaitDuration),
    UntilEvent {
        /// An `rp` event name.
        event: String,
        timeout: Duration,
    },
    Until {
        condition: Expression,
        /// Re-evaluation interval; the document default is 10 s.
        poll_interval: Duration,
        timeout: Duration,
    },
}

/// A fixed wait's length: a literal duration, or an expression evaluated
/// once as the wait begins, which must yield a document duration string.
#[derive(Clone, Debug, PartialEq)]
pub enum WaitDuration {
    Literal(Duration),
    Expr(Expression),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Log {
    pub level: LogLevel,
    pub message: String,
    /// Expression values rendered into the structured log record, in
    /// key order.
    pub values: BTreeMap<String, Expression>,
}

/// `debug` (the document default), `info` or `warn`, matching the
/// workspace logging rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogLevel {
    #[default]
    Debug,
    Info,
    Warn,
}

/// A document-global trigger.
#[derive(Clone, Debug, PartialEq)]
pub struct Trigger {
    /// Unique within the document.
    pub id: String,
    pub on: TriggerSource,
    /// Fire gate over `event.*` + the usual namespaces; absent = always.
    pub when: Option<Expression>,
    /// Phase gate evaluated at fire time (the document's `while` field).
    pub while_gate: Option<Expression>,
    /// Minimum interval between firings.
    pub cooldown: Option<Duration>,
    /// Fire at most once per session.
    pub once: bool,
    /// The trigger's instruction block (the document's `do` field).
    pub actions: Vec<Instruction>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TriggerSource {
    /// An `rp` SSE event name, or the synthetic `correction_requested`.
    Event(String),
    /// The engine calls the tool on the interval; the result becomes
    /// `event.*`.
    Poll {
        tool: String,
        args: BTreeMap<String, ArgValue>,
        interval: Duration,
    },
}
