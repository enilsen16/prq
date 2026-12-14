import ael.change
import ael.ref

change.Change("item_shadow_note") {
    title = "Move the shadow note off Item"
    statement = "classify::Item carries a shadow::Note field, so the whose-turn model depends on the shadow approver."
    rationale = "Waived while the note moves into a type turns owns, or main attaches it after classify. Delete this file in that PR. The waiver covers every forbidden import from component.turns, so review turns imports by hand until then."
    waivers = [
        change.Waiver {
            rule = "arch/forbidden-dep"
            scope = [ref.component("turns")]
            reason = "classify.rs:476 Item.shadow uses crate::shadow::Note."
        }
    ]
}
