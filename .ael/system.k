import ael
import ael.impl
import ael.ref

c = ref.component

ael.Component("foundation") {
    title = "Foundation"
    statement = "Leaf helpers: dates, text and JSON helpers, state paths, bounded parallelism, the error shape, and read-only notes."
    forbids = [ael.Forbid(c("providers")) { reason = "Helpers sit below everything." }, c("turns"), c("analysis"), c("judge"), c("shadow_approver"), c("cli")]
}
ael.Component("providers") {
    title = "Providers"
    statement = "Read pull requests from GitHub (gh) and Bitbucket (bb)."
    uses = [c("foundation"), c("turns")]
    forbids = [ael.Forbid(c("shadow_approver")) { reason = "Readers must not depend on the approver; prq list/next work without it." }, c("cli")]
}
ael.Component("turns") {
    title = "Turns"
    statement = "Decide whose turn each pull request is and the facts that need the clock or settings."
    uses = [c("foundation"), c("analysis")]
    forbids = [ael.Forbid(c("shadow_approver")) { reason = "Whose-turn is the core answer and must not depend on the shadow approver." }, c("judge"), c("cli")]
}
ael.Component("analysis") {
    title = "Diff analysis"
    statement = "Read a diff alone and report areas, symbols, literals, stacks and watch hits."
    uses = [c("foundation")]
    forbids = [ael.Forbid(c("providers")) { reason = "Works on a diff alone, with no network." }, c("shadow_approver"), c("turns"), c("cli"), c("ureq")]
}
ael.Component("judge") {
    title = "Model judge"
    statement = "Ask one model fixed yes-or-no questions about a diff. The only code that calls the network directly."
    uses = [c("ureq")]
    forbids = [c("shadow_approver"), c("cli")]
}
ael.Component("shadow_approver") {
    title = "Shadow approver"
    statement = "Record what prq would do with each PR, compare it with what people did, and report review stats."
    uses = [c("providers"), c("turns"), c("analysis"), c("judge"), c("foundation")]
    forbids = [c("cli")]
}
ael.Component("cli") {
    title = "CLI"
    statement = "Parse commands and print JSON."
}
ael.Component("ureq") {
    title = "ureq"
    statement = "HTTP client."
    external = True
}

impl.Bind(c("foundation")) { owns = [impl.glob("src/time.rs"), impl.glob("src/shared.rs"), impl.glob("src/parallel.rs"), impl.glob("src/fail.rs"), impl.glob("src/notes.rs")] }
impl.Bind(c("providers")) { owns = [impl.glob("src/github.rs"), impl.glob("src/bitbucket.rs"), impl.glob("src/searchable.rs")] }
impl.Bind(c("turns")) { owns = [impl.glob("src/classify.rs"), impl.glob("src/facts.rs"), impl.glob("src/units.rs")] }
impl.Bind(c("analysis")) { owns = [impl.glob("src/describe.rs"), impl.glob("src/diff.rs"), impl.glob("src/watch.rs"), impl.glob("src/literals.rs"), impl.glob("src/summary.rs"), impl.glob("src/stack.rs")] }
impl.Bind(c("judge")) { owns = [impl.glob("src/judge.rs")] }
impl.Bind(c("shadow_approver")) { owns = [impl.glob("src/shadow.rs"), impl.glob("src/report.rs"), impl.glob("src/stats.rs"), impl.glob("src/verdict.rs")] }
impl.Bind(c("cli")) { owns = [impl.glob("src/main.rs"), impl.glob("build.rs")] }
