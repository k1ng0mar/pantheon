# UX writing

Product UI text: buttons, dialogs, forms, settings, empty states,
errors, permissions, feedback. Marketing copy lives in
`marketing-copy.md`. The boundary matters because the tests
differ. Marketing copy persuades. UI copy predicts.

Core test: the words help someone predict what happens next. A
shorter version that changes the answer fails, however clean it
reads.

## Procedure

### Read the screen, then the handler

Start from the user's task, surrounding controls, and actual
behaviour. With code available, read the handler, the state
changes, and the existing strings before rewriting any of them. A
screenshot cannot establish behaviour. A button labelled Delete
might soft-delete, archive, or erase permanently, and the copy
must match the handler, never the hope.

A missing fact that would change the wording gets one focused
question to the owner, or a flag outside the interface. Policy,
deadlines, refund rules, retention windows, and guarantees are
never guessed to make a sentence complete.

### Write the controls first

Name the immediate action and its target. Replace vague
confirmation with the verb that distinguishes the choices:
requesting versus joining, opening a picker versus executing,
closing versus declining, removing versus deleting permanently.
Follow the product's own terms, capitalization, and platform
conventions.

Then the cover-the-body test: read only the title, current
values, and controls. What could still be misunderstood? Restore
only the facts that answer that question. Cut instructions that
narrate the controls, repeated questions, and generic reassurance.
Omit a slot entirely when it adds nothing. Leave good copy
unchanged; restraint is part of the audit, and already-good
surfaces get marked do-not-touch.

### Keep decision-changing facts

Four checks. Apply the ones the surface touches.

- Scope: which object, account, or count is affected. Selected
  versus page versus all matches versus workspace. Exports state
  format, unexpected fields, recipient, delivery, and expiry.
- Access: role versus seat cost versus sign-in status. Who gains
  which rights, what stays restricted, when sharing starts. Keep
  the qualifying noun when shortening would broaden access.
- Commitment: cancellations state when access ends, renewal
  behaviour, refunds, and amounts still due, with dates. Remove,
  trash, and permanent loss are different words for different
  facts. Who can recover what, until when.
- State: first use, no matches, loading, and failure are four
  different surfaces wearing similar clothes. Each offers the
  available next step. Errors name what failed, what survived,
  and how to recover. Feedback matches reality: pending, sent,
  and delivered are different claims. Undo windows state their
  real length. Never invent a retry, timer, or control the
  product does not have.

### Edit in place

Preserve behaviour, accessible names, required legal wording,
localization keys, placeholders, and plural forms. Check long
values, empty fields, singular and plural, and narrow widths
after editing. Final silent pass: compare the copy against source
facts (actor, restriction, amount, time, recovery path), restore
missing consequences at the point of choice, remove duplicates.

## Surfaces

### Buttons and controls

Verb plus object where the object is not obvious from context.
The destructive action names its target. The safe action names
what it preserves. Two buttons reading Yes and No under a
paragraph of consequences fail the cover-the-body test.

### Destructive confirmations

Title states the action and scope. Body states what is lost, who
else is affected, and whether recovery exists with its deadline.
Controls repeat the verb. Type-to-confirm only where the loss is
severe and irreversible, and the required text matches the object
name exactly.

### Error messages

What failed, in the user's terms. What survived: their input,
their work, their money. How to recover: the next action that
actually works. Error codes ride along for support, never instead
of the explanation. Blame stays out. "Something went wrong" is a
placeholder that shipped.

### Form errors

Inline, beside the field, specific about the fix. Input survives
a failed submit. Focus moves to the first problem. Labels stay
visible; placeholders are examples, never labels. Help text sits
near its field. Validation timing respects typing: errors on blur
or submit, clearing as the user fixes them.

### Empty states

First use explains purpose and offers the primary action, with a
glimpse of the populated state where that helps. No-matches states
name the filter or search that produced nothing and offer to
clear it. Error states offer retry only when retry can work.
Sample data is labelled as sample data.

### Onboarding

Time to first value is the metric. Steps name the outcome, not
the feature tour. Checklists stay short enough to finish.
Tooltips cap at a handful and point at real controls. Skipping is
always visible, and skipped setup stays findable later. Copy that
reads like documentation gets cut to the decision in front of the
user.

### Permission prompts

Ask in context, at the moment the benefit is visible. State what
the permission enables, what happens without it, and how to
change the decision later. The system prompt is the last step,
never the first explanation.

### Loading and success states

Loading copy names what is happening when the wait is long enough
to wonder. Success confirms the specific outcome: what was saved,
sent, or charged, and where to see it. Progress claims match real
progress. A spinner with "almost done" for forty seconds is a
false claim.

### Notifications and email

Subject and first line carry the event and its consequence.
Transactional mail states amounts, dates, and deadlines exactly
as policy provides. One message, one job. Notification copy
survives truncation on a lock screen: the deciding fact comes
first.

### Settings and help

Setting names describe the outcome, descriptions state the
consequence of each position. Defaults are visible. Help text
answers the question the label raises, in the product's terms,
without sending the reader to a manual for a toggle.
