# GPTComplete improvement plan

A direction to follow, not a specification. The goals and rules are fixed. The
methods, exact numbers and order of small steps can change as we learn.

## Goal

Make GPTComplete noticeably more useful by showing the **same tiny model** what
you just changed and what the names near the caret mean, then training it to
use that. In particular:

- suggest the right new thing instead of repeating an old word
- follow the edits being made, such as updating calls after changing a function
- write longer suggestions when it is confident

## Rules

- **The model does not grow.** Its file size, total context and work per token
  stay at or below today's: about 60 MB and 1,280 tokens.
- **It runs well on low-end CPUs.** New context must not slow down typing. Time
  saved makes GPTComplete faster; it doesn't pay for a bigger model.
- **It works in any language**, including comments and prose. It must also work
  with no recent edits, definitions or language server.
- **Predictions stay local.** Recent edits are used on this computer only.
  Nothing is uploaded.
- **We build on the current MoE model.** New training starts from its weights,
  not from scratch.
- **Each quality comparison takes about 10 minutes.** Training and data
  preparation can take longer. We don't ship a model that looks worse.

## Decided

| Topic | Decision |
|---|---|
| Context | 768 before the caret, 256 recent edits, 128 definitions, 128 below |
| Recent edits | Shown to the model as compact edit notes |
| Suggestions | Only insert text at the caret, as today |
| Base | The current MoE model, keeping its tokenizer and expert layout |
| Training method | Switch from AdamW to Muon, if a short trial confirms it helps |
| Edit data | CommitPackFT may be downloaded if it looks like good training data |
| Candidate lines | Default of 2 instead of 4; 1 to 4 stay selectable |

The new context split replaces today's 1,024 before the caret, 128 from
elsewhere and 128 below. The 128 from elsewhere goes away as a separate part.

## Steps

### 1. Tidy up the current version

- Make 2 candidate lines the default.
- Choose between the previous calibration and the current one. A quick
  comparison found no clear difference; the suggestion is to go back to the
  previous one.
- Run the remaining targeted tests and update the GPTComplete guide.

### 2. Make it faster on the CPU

Look for work we can avoid without changing suggestions, such as:

- repeated calculations when searching the model's recent memory
- checking likely continuations one token at a time instead of together

A faster way to choose from all possible tokens is an optional extra. It could
change suggestions, so it needs a safe fallback. Keep only changes that help.

### 3. Give it better context

**Compact edit notes** show what changed, with just enough nearby text to make
sense, for example `getUser(id) → getUser(id, ctx)`. Related edits are merged,
and the most useful ones are kept when space runs out.

**Definition cards** are short descriptions of names near the caret, such as
function signatures and fields, including those from other files. They can come
from language servers, or from plain text when there isn't one.

Guidelines:

- The split is a set of limits. Code before the caret can use any space that
  edits and definitions leave empty.
- Changing this context makes the model reread the code after it. Prepare it in
  the background when typing pauses, and leave it unchanged while typing.
- The editor and the training data must use the same format, so settle the
  format before the long training run.
- Don't ship the new context before a model trained to use it is ready.

### 4. Prepare the training data

- Look at a sample of CommitPackFT before using all of it. Keep only clearly
  permissive licenses, and filter out poor, duplicate or generated changes.
- Turn commits into editing examples: some changes become recent edits, and the
  model learns to write the text added by a later one. Commits don't record
  the order of edits, so we have to simulate it.
- Build definition examples from the code we already have. Simple made-up
  edits, such as renames and added parameters, can add variety. They are also
  the fallback if CommitPackFT turns out to be poor.
- Keep plenty of ordinary code and prose so the model doesn't lose what it
  already knows.
- Include examples with missing, unrelated or misleading context, so it doesn't
  copy edits blindly.
- Keep the test projects out of the training data, including any copies of them
  in the commit data.

### 5. Retrain the current model

1. **Adapt the trainer** to start from the current weights and use the new
   context. Only the weights carry over: Muon starts with fresh training state
   and probably needs different settings. Some parts of the model may work
   better if they stay on AdamW.
2. **Run a short trial** of Muon and AdamW, with the same starting weights, data
   and training time. Published results for Muon mostly come from training
   larger models from scratch, so it may not help as much here. Use Muon unless
   it's clearly no better, or is unstable.
3. **Do one long run** with the better method. It must be possible to pause and
   resume it, and it must follow the adjustable GPU temperature limit.
4. **Finish with the same kind of tuning as today**, so the model works well in
   its compact int8 form.

**Optional:** learning from its own mistakes. The small model writes a line and
the bigger teacher model scores it, with the real code still the main target.
The teacher is only used for training. Since evidence for this at our size is
mixed, try it briefly before adding it to the long run.

### 6. Check, tune and ship

- Do one short comparison with the current model. Look for more correct
  suggestions and fewer wrong old words, with ordinary completion no worse. Also
  try examples with recent edits and without them.
- Check speed with few CPU threads, then try it on a real low-end laptop.
- Update the calibration only if the new model needs it.
- Ship the model and its new context together, and update the guide.

Everyday use decides whether it's really better. A short check only catches big
differences.

## Ideas for later

- Editing or replacing existing code, or jumping to the next edit. This is
  much riskier for such a small model, so it isn't part of this change.
- A lookup memory that replaces some of the model's expert weights. It must not
  make the model bigger or slower, and would probably need training from
  scratch.
- Other small training improvements, such as predicting how much code is left
  to write.

## Main risks

| Risk | What we can do |
|---|---|
| Less code before the caret hurts ordinary completion | Give it unused space, train with mixed layouts, adjust the split |
| It copies recent edits too eagerly | Train with misleading edits and check for wrong old words |
| It forgets general knowledge | Keep plenty of ordinary data and train carefully |
| Commits don't look like real typing | Filter them and mix in other kinds of examples |
| Muon doesn't help when continuing training | Find out in the short trial and keep AdamW if needed |
| New context slows down weak laptops | Update it only in the background and use fewer tokens if needed |

None of these gains are proven for a model this small. If a step doesn't help,
change or drop it instead of making the model bigger.

## Progress

- [x] 1. Tidy up the current version: 2 lines by default, the previous
  calibration again
- [x] 2. Make it faster on the CPU: a quicker search of the model's memory, and
  several guessed tokens are read together. The faster way to choose from all
  possible tokens was left out, because it could change suggestions.
- [x] 3. Give it better context: edit notes and definition cards, prepared in
  the background. They stay off until a model trained to use them ships.
  Definitions come from the text of the open files for now, not from language
  servers.
- [x] 4. Prepare the training data: permissively licensed commits, and edits
  made from our own files. Most commit files are small enough to fit in view,
  so almost all definition examples come from our own files.
- [ ] 5. Retrain the current model. The short GPU trial is done: Muon at 5e-4
  had the lowest loss on all four checks, ahead of Muon and AdamW at 1e-3, but
  accuracy was nearly tied. Compared with the starting weights it was better on
  edit examples and about the same on ordinary text. Notes help only a little
  so far. The long run has not been started.
- [ ] 6. Check, tune and ship
