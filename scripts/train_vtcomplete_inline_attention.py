#!/usr/bin/env python3
"""Train the small language model used by GPTComplete.

A causal transformer reads text as subword tokens (byte pairs, as large
language models do), so it can write any text: names it has never seen,
comments, prose, and languages of the user's own. It reads 1280 tokens: notes
(up to 128 tokens of definitions of names near the caret, then up to 256 of
what was edited lately), up to 128 tokens of the text just below the caret,
which the prediction is to fit before, and the text before the caret, which
takes the room the others leave (768 tokens or more). Positions are relative
(rotary), so the editor can slide the window along as the user types instead
of starting over.

Training has two stages. The first teaches general prediction of the next
token on every language and on prose; some files were written by the export
in a made-up language, which teaches the model to pick up a language it does
not know from the text in front of it. The second stage tunes the model for
completion: the weights are trained as they will be stored (one byte each),
long tokens count for more because they save more typing, and the model is
trained to choose among the tokens that start with what the user typed.

Training uses PyTorch (a GPU makes it quick). The editor evaluates the stored
weights on the CPU with its own code and needs neither.

    python scripts/fetch_vtcomplete_inline_corpus.py CORPUS
    cargo build --release --example vtcomplete_inline_bench
    vtcomplete_inline_bench --export DIR CORPUS/train CORPUS/unseen
    python -I scripts/filter_vtcomplete_inline_commits.py COMMITS OUT \\
        --corpus CORPUS --held HELD
    vtcomplete_inline_bench --examples DIR ... (see `export_examples` there)
    python scripts/train_vtcomplete_inline_attention.py DIR \\
        --examples commits=0.15 --examples made=0.2 \\
        --start WEIGHTS --out assets/vtcomplete_inline_model.bin

`DIR` holds `subwords.bin`, `train.tok`, `valid.tok` and `unseen.tok` from
the export, and examples of writing with notes: `NAME.ex` with `NAME.idx`, and
`NAME-valid.ex` to measure with. `--start` continues from the weights of an
earlier checkpoint, with a new optimizer. The output is the subword merges followed by the weights as
signed bytes with one scale per matrix, the format `Network::decode` reads.
"""
import argparse
import math
import os
import queue
import struct
import subprocess
import threading
import time

import numpy as np
import torch
import torch.nn.functional as F
import torch.utils.checkpoint

LANGUAGES = 24
TOKEN = np.dtype([("token", "<u2"), ("language", "u1"), ("invented", "u1")])
MAGIC = b"VTNT6\0"
# A model whose feed-forward layers are sparse experts and which reads notes.
MAGIC_NOTES = b"VTNT8\0"
MASKED = -1e9
# What the model reads: at most `TOTAL` tokens, of which at most `NOTES` are
# notes, then at most `BELOW` the text under the caret, and the rest the
# window before the caret. The window always has room for `WINDOW` tokens.
TOTAL = 1280
NOTES = 384
BELOW = 128
WINDOW = 768
REFERENCE = NOTES + BELOW
# Most window positions scored at once: the output layer's scores for more
# would not fit in the device's memory.
SCORED = 1024
# Where the streams' windows begin and end. Teacher labels are laid out by it.
MARGIN = 16512
# How much a window token of an example counts: not at all (an edit that the
# notes give away), as ordinary text, or as what was to be written.
LEARN = np.array([0.0, 0.3, 3.0, 0.0], dtype=np.float32)


def read_subwords(blob):
    """The bytes of every token: single bytes, then one per merge, then the
    document start (no bytes)."""
    count = struct.unpack_from("<I", blob, 0)[0]
    spellings = [bytes([byte]) for byte in range(256)]
    for at in range(count):
        a, b = struct.unpack_from("<HH", blob, 4 + 4 * at)
        spellings.append(spellings[a] + spellings[b])
    return spellings + [b""]


def prefix_keys(spellings, count):
    """The first `count` bytes of each spelling as a number, or -1 for a
    spelling that is not longer than that (typing it all leaves nothing to
    complete)."""
    keys = np.full(len(spellings), -1, dtype=np.int64)
    for index, text in enumerate(spellings):
        if len(text) > count:
            keys[index] = int.from_bytes(text[:count], "little")
    return keys


def copy_kinds(tokens, following, at):
    """How copying would fare at the positions `at`: 0 when the three
    tokens ending there were seen before in view and the token that followed
    them then follows again (a copy is right), 1 when a copy would be wrong,
    2 when the three tokens were not seen before. Weighing positions of kind
    1 more teaches the model when the text in view misleads: when something
    new comes rather than a repeat of something old."""
    t = tokens.long()
    count, length = t.shape
    base = 16411  # More than the vocabulary, so the three tokens make one number.
    h = torch.full_like(t, -1)
    h[:, 2:] = (t[:, :-2] * base + t[:, 1:-1]) * base + t[:, 2:]
    index = torch.arange(length, device=t.device).expand(count, -1)
    order = (h * length + index).argsort(1)
    sorted_h = h.gather(1, order)
    earlier = torch.full_like(order, -1)
    same = (sorted_h[:, 1:] == sorted_h[:, :-1]) & (sorted_h[:, 1:] >= 0)
    earlier[:, 1:] = torch.where(same, order[:, :-1], torch.full_like(order[:, :-1], -1))
    previous = torch.full_like(order, -1).scatter(1, order, earlier).gather(1, at)
    guess = t.gather(1, (previous + 1).clamp(min=0, max=length - 1))
    kinds = torch.where(guess == following.long(), 0, 1)
    return torch.where(previous < 0, 2, kinds)


def rotate(x, cos, sin):
    """Rotary positions: turn each pair of cells by the position's angle."""
    pairs = x.unflatten(-1, (-1, 2))
    a, b = pairs[..., 0], pairs[..., 1]
    return torch.stack((a * cos - b * sin, a * sin + b * cos), -1).flatten(-2)


class Model(torch.nn.Module):
    def __init__(self, vocabulary, width, layers, heads, experts=1, top=1, expert_width=None):
        super().__init__()
        self.vocabulary, self.width, self.layers, self.heads = vocabulary, width, layers, heads
        # Sparse feed-forward layers: each position is sent to the `top` of
        # `experts` small layers a router picks for it. More is stored than
        # one position computes, so the model knows more at the same speed.
        self.experts, self.top = experts, top
        self.expert_width = expert_width or 4 * width
        self.aux = None
        parameter = lambda *shape, scale: torch.nn.Parameter(torch.randn(*shape) * scale)
        inner = 1 / math.sqrt(width)
        # Also the output layer: a token is scored by its own description.
        self.token = parameter(vocabulary, width, scale=0.05)
        self.language = parameter(LANGUAGES, width, scale=0.05)
        # What a position belongs to: the window, elsewhere, or below.
        self.segment = parameter(3, width, scale=0.05)
        # How a window position came to stand above the text below: nothing
        # known, it stood there when reading began, or it was typed since.
        self.origin = parameter(3, width, scale=0.05)
        self.blocks = torch.nn.ModuleList()
        for _ in range(layers):
            block = torch.nn.Module()
            block.gain1 = torch.nn.Parameter(torch.ones(width))
            block.bias1 = torch.nn.Parameter(torch.zeros(width))
            block.query = parameter(width, width, scale=inner)
            block.key = parameter(width, width, scale=inner)
            block.value = parameter(width, width, scale=inner)
            block.project = parameter(width, width, scale=inner / math.sqrt(2 * layers))
            block.gain2 = torch.nn.Parameter(torch.ones(width))
            block.bias2 = torch.nn.Parameter(torch.zeros(width))
            if experts > 1:
                hidden_width = self.expert_width
                block.router = parameter(experts, width, scale=0.01)
                block.expand = parameter(experts, hidden_width, width, scale=math.sqrt(2 / width))
                block.expand_bias = torch.nn.Parameter(torch.zeros(experts, hidden_width))
                block.reduce = parameter(
                    experts, width, hidden_width, scale=inner / math.sqrt(2 * layers * hidden_width / width)
                )
            else:
                block.expand = parameter(4 * width, width, scale=math.sqrt(2 / width))
                block.expand_bias = torch.nn.Parameter(torch.zeros(4 * width))
                block.reduce = parameter(width, 4 * width, scale=inner / math.sqrt(8 * layers))
            block.reduce_bias = torch.nn.Parameter(torch.zeros(width))
            self.blocks.append(block)
        self.final_gain = torch.nn.Parameter(torch.ones(width))
        self.final_bias = torch.nn.Parameter(torch.zeros(width))
        self.output_bias = torch.nn.Parameter(torch.zeros(vocabulary))

    @staticmethod
    def normalize(x, gain, bias):
        centered = x - x.mean(-1, keepdim=True)
        return centered * torch.rsqrt((centered * centered).mean(-1, keepdim=True) + 1e-5) * gain + bias

    def forward(self, batch, weights=None):
        """Scores over the vocabulary at the positions to be scored."""
        w = weights or dict(self.named_parameters())
        tokens, language = batch["tokens"], batch["language"]
        count, length = tokens.shape
        heads, width = self.heads, self.width
        device = tokens.device
        hidden = (
            w["token"][tokens]
            + w["language"][language.clamp(max=LANGUAGES - 1)][:, None, :]
            + w["segment"][batch["segment"]]
            + w["origin"][batch["origin"]]
        )
        size = width // heads
        rate = 10000.0 ** (-torch.arange(size // 2, device=device) / (size // 2))
        # Each part has its own place in the order of positions, however
        # much of the part before it is there. All heads turn alike.
        angle = batch["place"][:, None, :, None].float() * rate
        cos, sin = angle.cos(), angle.sin()
        split = lambda x: x.view(count, length, heads, size).transpose(1, 2)

        def block(hidden, layer):
            name = lambda part: w[f"blocks.{layer}.{part}"]
            normal = self.normalize(hidden, name("gain1"), name("bias1"))
            query, key, value = (split(normal @ name(part).T) for part in ("query", "key", "value"))
            query, key = rotate(query, cos, sin), rotate(key, cos, sin)
            mixed = F.scaled_dot_product_attention(query, key, value, is_causal=True)
            mixed = mixed.transpose(1, 2).reshape(count, length, width)
            hidden = hidden + mixed @ name("project").T
            normal = self.normalize(hidden, name("gain2"), name("bias2"))
            if self.experts == 1:
                expanded = torch.relu(normal @ name("expand").T + name("expand_bias"))
                return hidden + expanded @ name("reduce").T + name("reduce_bias"), hidden.new_zeros(())
            flat = normal.reshape(-1, width)
            # The router decides in full precision, as the editor does.
            logits = flat.float() @ name("router").float().T
            chances = logits.softmax(-1)
            gate, chosen = chances.topk(self.top, -1)
            if self.top > 1:
                gate = gate / gate.sum(-1, keepdim=True)
            out = torch.zeros(flat.shape, dtype=torch.float32, device=flat.device)
            expand, expand_bias, reduce = name("expand"), name("expand_bias"), name("reduce")
            # One expert at a time over the positions sent to it (a padded
            # batched product computes the same and is no faster here).
            for expert in range(self.experts):
                rows, slot = (chosen == expert).nonzero(as_tuple=True)
                if rows.numel() == 0:
                    continue
                inner_cells = torch.relu(flat[rows] @ expand[expert].T + expand_bias[expert])
                result = (inner_cells @ reduce[expert].T).float() * gate[rows, slot, None]
                out = out.index_add(0, rows, result)
            # Keep the experts evenly used (Switch Transformer), and the
            # router's scores small (z-loss).
            used = F.one_hot(chosen[:, 0], self.experts).float().mean(0)
            balance = self.experts * (used * chances.mean(0)).sum()
            size = torch.logsumexp(logits, -1).pow(2).mean()
            aux = 0.01 * balance + 0.001 * size
            return hidden + out.view_as(hidden).to(hidden.dtype) + name("reduce_bias"), aux

        aux = hidden.new_zeros((), dtype=torch.float32)
        for layer in range(self.layers):
            if torch.is_grad_enabled():
                # Recomputed on the way back instead of kept: long windows
                # would not fit in the device's memory otherwise.
                hidden, extra = torch.utils.checkpoint.checkpoint(block, hidden, layer, use_reentrant=False)
            else:
                hidden, extra = block(hidden, layer)
            aux = aux + extra.float()
        self.aux = aux
        at = batch["at"][..., None].expand(-1, -1, width)
        final = self.normalize(hidden.gather(1, at), w["final_gain"], w["final_bias"])
        return final @ w["token"].T + w["output_bias"]

    def loss(self, batch, weights=None, typed=None):
        """Loss and correctness of every window position's guess at the next
        token. `typed` is (positions, lengths, keys): at those positions the
        guess is also made knowing the first `lengths` bytes of the answer,
        as when the user has typed them; `keys[n]` are the vocabulary's
        prefix keys of `n` bytes."""
        scores = self.forward(batch, weights).float()
        following = batch["next"]
        losses = F.cross_entropy(scores.transpose(1, 2), following, reduction="none")
        correct = scores.argmax(-1) == following
        result = {"loss": losses, "correct": correct}
        if "kd_ids" in batch:
            # The teacher's likeliest next tokens where its tokens and ours
            # agree: cross-entropy against its distribution, renormalized
            # over the candidates that are tokens of ours.
            ids, chances = batch["kd_ids"], batch["kd_probs"]
            present = ids != 65535
            chances = chances * present
            mass = chances.sum(-1, keepdim=True)
            target = chances / mass.clamp(min=1e-6)
            picked = scores.gather(-1, ids.masked_fill(~present, 0))
            log_chances = picked - torch.logsumexp(scores, -1, keepdim=True)
            usable = mass[..., 0] > 0.05
            result.update(
                kd_loss=-(target * log_chances).sum(-1).masked_fill(~usable, 0.0),
                kd_usable=usable,
            )
        if typed is not None:
            positions, lengths, keys = typed
            rows = scores.gather(1, positions[..., None].expand(-1, -1, scores.shape[-1]))
            answer = following.gather(1, positions)
            table = keys[lengths]  # positions' keys of their typed length, for every token
            wanted = table.gather(-1, answer[..., None])
            usable = wanted[..., 0] >= 0
            rows = rows.masked_fill(table != wanted, MASKED)
            typed_loss = torch.logsumexp(rows, -1) - rows.gather(-1, answer[..., None])[..., 0]
            result.update(
                typed_loss=typed_loss.masked_fill(~usable, 0.0),
                typed_correct=(rows.argmax(-1) == answer) & usable,
                typed_usable=usable,
            )
        return result

    def order(self):
        names = ["token", "language", "segment", "origin"]
        router = ("router",) if self.experts > 1 else ()
        for layer in range(self.layers):
            names += [
                f"blocks.{layer}.{part}"
                for part in (
                    "gain1", "bias1", "query", "key", "value", "project",
                    "gain2", "bias2", *router, "expand", "expand_bias", "reduce", "reduce_bias",
                )
            ]
        return names + ["final_gain", "final_bias", "output_bias"]

    def as_stored(self):
        """The weights the editor will see, in a form training can pass
        through: each matrix rounded to 255 levels of its largest value."""
        weights = {}
        for name, value in self.named_parameters():
            if value.ndim == 1 or name.endswith("router") or name.endswith("expand_bias"):
                weights[name] = value
            elif value.ndim == 3:
                # One scale per expert.
                scale = value.detach().abs().amax(dim=(1, 2), keepdim=True).clamp(min=1e-12) / 127
                rounded = torch.clamp(torch.round(value.detach() / scale), -127, 127) * scale
                weights[name] = value + (rounded - value).detach()
            else:
                scale = value.detach().abs().max() / 127
                rounded = torch.clamp(torch.round(value.detach() / scale), -127, 127) * scale
                weights[name] = value + (rounded - value).detach()
        return weights

    def stored(self):
        """Weights as written to disk, and the values the editor will see."""
        stored, restored = {}, {}
        for name, value in self.named_parameters():
            value = value.detach().float()
            if value.ndim == 1 or name.endswith("router") or name.endswith("expand_bias"):
                stored[name] = (None, value.cpu().numpy().astype("<f4"))
                restored[name] = value
            elif value.ndim == 3:
                # Each expert's matrix as its own scale and bytes.
                parts, rows = [], []
                for matrix in value:
                    scale = float(matrix.abs().max()) / 127 or 1.0
                    compact = torch.clamp(torch.round(matrix / scale), -127, 127)
                    parts.append((scale, compact.cpu().numpy().astype(np.int8)))
                    rows.append(compact * np.float32(scale))
                stored[name] = ("experts", parts)
                restored[name] = torch.stack(rows)
            else:
                scale = float(value.abs().max()) / 127 or 1.0
                compact = torch.clamp(torch.round(value / scale), -127, 127)
                stored[name] = (scale, compact.cpu().numpy().astype(np.int8))
                restored[name] = compact * np.float32(scale)
        return stored, restored


class Data:
    """A token stream with the lookups needed to cut training windows."""

    def __init__(self, tokens, device):
        self.device = device
        self.count = len(tokens)
        self.tokens = np.empty(self.count, dtype=np.uint16)
        self.language = np.empty(self.count, dtype=np.uint8)
        for at in range(0, self.count, 1 << 25):
            part = np.asarray(tokens[at : at + (1 << 25)])
            self.tokens[at : at + len(part)] = part["token"]
            self.language[at : at + len(part)] = part["language"]
        # Share of batches given the text below.
        self.below_share = 0.6
        # A teacher's labels (`teacher_vtcomplete_inline.py`), when attached.
        self.kd = None
        self.kd_share = 0.0

    def attach_kd(self, path, share):
        """Read a teacher's labels; `share` of the windows are cut where
        there are labels."""
        with open(path, "rb") as source:
            magic = source.read(6)
            assert magic == b"VTKD1\0", f"{path} is not a teacher label file"
            chunk, candidates, chunks = struct.unpack("<III", source.read(12))
            starts = np.frombuffer(source.read(8 * chunks), dtype="<u8").astype(np.int64)
        record = np.dtype([("ids", "<u2", (chunk, candidates)), ("probs", "<f2", (chunk, candidates))])
        header = 6 + 12 + 8 * chunks
        done = (os.path.getsize(path) - header) // record.itemsize
        # Chunks are labelled in a spread order: look them up sorted.
        order = np.argsort(starts[:done], kind="stable")
        self.kd = {
            "chunk": chunk,
            "candidates": candidates,
            "starts": starts[:done][order],
            "order": order,
            "records": np.memmap(path, dtype=record, mode="r", offset=header, shape=(done,)),
        }
        self.kd_share = share
        return done

    def kd_rows(self, starts, length):
        """The teacher's labels for the windows at `starts`: for each window
        position, the candidates for the token after it (none where the
        window lies outside the labelled chunks)."""
        kd = self.kd
        ids = np.full((len(starts), length, kd["candidates"]), 65535, dtype=np.uint16)
        probs = np.zeros((len(starts), length, kd["candidates"]), dtype=np.float16)
        if len(kd["starts"]):
            found = np.searchsorted(kd["starts"], starts, side="right") - 1
            for row, (start, chunk) in enumerate(zip(starts, found)):
                if chunk < 0:
                    continue
                first = start - kd["starts"][chunk] + 1
                if first + length <= kd["chunk"]:
                    record = kd["records"][kd["order"][chunk]]
                    ids[row] = record["ids"][first : first + length]
                    probs[row] = record["probs"][first : first + length]
        return ids, probs

    def token_ids(self, index):
        return self.tokens[index].astype(np.int64)

    def layout(self, random):
        """How many tokens a batch's windows get from below."""
        if random.random() >= self.below_share:
            return 0
        # Mostly a full passage; sometimes the file ends soon.
        return BELOW if random.random() < 0.8 else int(random.integers(8, BELOW))

    def rows(self, starts, random, below=None, length=None):
        """The windows starting at `starts` with the text below them, as
        arrays still on the CPU. Without notes the window takes their room."""
        count = len(starts)
        if below is None:
            below = self.layout(random)
        length = length or TOTAL - below
        reference = np.zeros((count, below), dtype=np.int64)
        origin = np.zeros((count, below + length), dtype=np.uint8)
        if below:
            for row, start in enumerate(starts):
                # Mostly what follows at once.
                skip = 0 if random.random() < 0.7 else int(random.integers(1, 64))
                reference[row] = start + length + 1 + skip + np.arange(below)
                # The end of the window is being typed in above that text,
                # as in the editor: there the text below follows the caret
                # at every step, and what was typed since reading began is
                # marked. A few tokens are typed, or any number.
                typed = int(random.integers(0, 97)) if random.random() < 0.5 else int(random.integers(0, length + 1))
                origin[row, below:] = 1
                origin[row, below + length - typed :] = 2
        index = np.concatenate([reference, starts[:, None] + np.arange(length + 1)[None, :]], 1)
        tokens = self.token_ids(index)
        # A long window is scored at its start, where little comes before,
        # or at its end, where much does.
        scored = min(length, SCORED)
        first = 0 if random.random() < 0.5 else length - scored
        at = np.broadcast_to(below + first + np.arange(scored), (count, scored))
        place = np.concatenate([NOTES + np.arange(below), REFERENCE + np.arange(length)])
        segment = np.concatenate([np.full(below, 2), np.zeros(length, dtype=np.int64)])
        # The first tokens of a window have less to go on than in the editor.
        learn = np.ones((count, scored), dtype=np.float32)
        learn[:, : max(scored // 4 - first, 0)] = 0.25
        rows = {
            "tokens": tokens[:, :-1],
            "next": np.take_along_axis(tokens, at + 1, 1),
            "at": at.copy(),
            "place": np.broadcast_to(place, (count, len(place))).copy(),
            "segment": np.broadcast_to(segment, (count, len(segment))).copy(),
            "origin": origin,
            "learn": learn,
            "language": self.language[starts + length].astype(np.int64),
        }
        if self.kd is not None:
            rows["kd_ids"], rows["kd_probs"] = self.kd_rows(starts + first, scored)
        return rows

    def starts(self, size, random):
        """Where a batch's windows start."""
        kd = self.kd
        if kd is not None and len(kd["starts"]) and random.random() < self.kd_share:
            # Windows inside labelled chunks.
            chunks = random.integers(0, len(kd["starts"]), size)
            return kd["starts"][chunks] + random.integers(0, kd["chunk"] - TOTAL - 1, size)
        return random.integers(MARGIN, self.count - 2 * MARGIN, size)


class Examples:
    """Examples of writing with notes, as `vtcomplete_inline_bench
    --examples` exports them (see `examples.rs` there for the format)."""

    def __init__(self, path):
        self.numbers = np.memmap(path, dtype="<u2", mode="r")
        self.index = np.fromfile(os.path.splitext(path)[0] + ".idx", dtype="<u8").astype(np.int64)
        self.count = len(self.index)
        assert self.count, f"{path} holds no examples"

    def rows(self, picks, notes=True):
        """The examples numbered `picks`, as arrays still on the CPU, each
        filled up at its end. Without `notes` they are left out."""
        parts = []
        for start in self.index[picks]:
            sizes = self.numbers[start : start + 6].astype(np.int64)
            noted, below, window, typed, language, _ = sizes
            at = start + 6
            tokens = self.numbers[at : at + noted + below + window].astype(np.int64)
            if not notes:
                tokens, noted = tokens[noted:], 0
            parts.append((tokens, int(noted), int(below), int(window) - 1, int(typed), int(language)))
        count = len(parts)
        length = max(noted + below + window for _, noted, below, window, _, _ in parts)
        scored = min(max(window for _, _, _, window, _, _ in parts), SCORED)
        assert length <= TOTAL, f"an example of {length} tokens"
        zeros = lambda size, kind: np.zeros((count, size), dtype=kind)
        rows = {
            "tokens": zeros(length, np.int64),
            "next": zeros(scored, np.int64),
            "at": zeros(scored, np.int64),
            "place": zeros(length, np.int64),
            "segment": zeros(length, np.int64),
            "origin": zeros(length, np.uint8),
            "learn": zeros(scored, np.float32),
            "aim": zeros(scored, bool),
            "language": np.array([language for *_, language in parts], dtype=np.int64),
        }
        for row, (tokens, noted, below, window, typed, _) in enumerate(parts):
            reference = noted + below
            end = reference + window
            rows["tokens"][row, :end] = tokens[:end] & 0x3FFF
            rows["place"][row, :end] = np.concatenate([
                np.arange(noted), NOTES + np.arange(below), REFERENCE + np.arange(window),
            ])
            rows["segment"][row, :noted] = 1
            rows["segment"][row, noted:reference] = 2
            if below:
                rows["origin"][row, reference:end] = 1
                # The last token is only an answer.
                rows["origin"][row, max(end - max(typed - 1, 0), reference) : end] = 2
            here = min(window, scored)
            at = np.arange(end - here, end)
            answers = tokens[at + 1]
            rows["at"][row, :here] = at
            rows["next"][row, :here] = answers & 0x3FFF
            rows["learn"][row, :here] = LEARN[answers >> 14]
            rows["aim"][row, :here] = answers >> 14 == 2
        return rows


def to_batch(rows, device, language_dropout=0.0):
    """Move rows to the device and finish them."""
    batch = {key: torch.from_numpy(value).to(device, non_blocking=True) for key, value in rows.items()}
    batch["origin"] = batch["origin"].long()
    if language_dropout:
        dropped = torch.rand(len(batch["language"]), device=device) < language_dropout
        batch["language"] = batch["language"].masked_fill(dropped, 0)
    if "kd_ids" in batch:
        batch["kd_ids"], batch["kd_probs"] = batch["kd_ids"].long(), batch["kd_probs"].float()
    return batch


class Muon(torch.optim.Optimizer):
    """Muon: a step changes a matrix equally in all its directions, not
    mostly in the few that the gradient favours (the averaged gradient is
    made nearly orthogonal). Steps are sized so that AdamW's learning rates
    suit them too (as in Moonlight, arXiv 2502.16982). A stack of matrices,
    such as a layer's experts, is taken one matrix at a time."""

    def __init__(self, parameters, lr, momentum=0.95, weight_decay=0.01):
        super().__init__(parameters, {"lr": lr, "momentum": momentum, "weight_decay": weight_decay})

    @staticmethod
    def orthogonal(matrix, steps=5):
        x = matrix.float()
        wide = x.shape[-2] > x.shape[-1]
        if wide:
            x = x.mT
        x = x / x.norm(dim=(-2, -1), keepdim=True).clamp(min=1e-8)
        for _ in range(steps):
            # Newton-Schulz: pushes every singular value towards one.
            square = x @ x.mT
            x = 3.4445 * x + (-4.7750 * square + 2.0315 * square @ square) @ x
        return x.mT if wide else x

    @torch.no_grad()
    def step(self):
        for group in self.param_groups:
            rate, momentum = group["lr"], group["momentum"]
            for value in group["params"]:
                if value.grad is None:
                    continue
                state = self.state[value]
                if "average" not in state:
                    state["average"] = torch.zeros_like(value)
                average = state["average"].mul_(momentum).add_(value.grad)
                change = self.orthogonal(value.grad + momentum * average)
                size = 0.2 * math.sqrt(max(value.shape[-2:]))
                value.mul_(1 - rate * group["weight_decay"]).add_(change.to(value.dtype), alpha=-rate * size)


def make_optimizers(model, method, rate):
    """AdamW for everything, or Muon for the layers' matrices and AdamW for
    the rest: the token table and other lookups, routers, gains and biases."""
    adam = lambda parameters: torch.optim.AdamW(parameters, lr=rate, betas=(0.9, 0.98), weight_decay=0.01)
    if method == "adamw":
        return [adam(model.parameters())]
    parts = ("query", "key", "value", "project", "expand", "reduce")
    matrices, rest = [], []
    for name, value in model.named_parameters():
        (matrices if name.startswith("blocks.") and name.split(".")[-1] in parts else rest).append(value)
    return [Muon(matrices, lr=rate), adam(rest)]


class Feed:
    """Cuts training windows and gathers examples on other threads while
    the device computes. `examples` are pairs of examples and their share of
    the batches."""

    def __init__(self, data, examples, size, seed, workers=4):
        self.ready = queue.Queue(maxsize=4 * workers)
        self.stopped = False

        def work(seed):
            random = np.random.default_rng(seed)
            while not self.stopped:
                choice, rows = random.random(), None
                for one, share in examples:
                    choice -= share
                    if choice < 0:
                        rows = one.rows(random.integers(0, one.count, size))
                        break
                if rows is None:
                    rows = data.rows(data.starts(size, random), random)
                while not self.stopped:
                    try:
                        self.ready.put(rows, timeout=0.5)
                        break
                    except queue.Full:
                        pass

        self.threads = [threading.Thread(target=work, args=(seed + index,), daemon=True) for index in range(workers)]
        for thread in self.threads:
            thread.start()

    def next(self):
        return self.ready.get()

    def stop(self):
        self.stopped = True


@torch.no_grad()
def evaluate(model, data, count, keys, sizes, weights=None, size=8, below=BELOW):
    """Top-1 accuracy, loss per token and per byte over evenly spaced
    windows; also the accuracy with two bytes of the answer typed."""
    random = np.random.default_rng(7)
    starts = np.linspace(MARGIN, data.count - 2 * MARGIN, count).astype(np.int64)
    device = data.device
    totals = torch.zeros(6, dtype=torch.float64, device=device)
    for at in range(0, count, size):
        batch = to_batch(data.rows(starts[at : at + size], random, below, WINDOW), device)
        # Score the last three quarters of each window: in the editor the
        # model nearly always has at least that much context.
        skipped = batch["next"].shape[1] // 4
        scored = torch.arange(skipped, batch["next"].shape[1], device=device)
        positions = scored[None, ::4].expand(len(batch["language"]), -1)
        with torch.autocast(device, dtype=torch.bfloat16, enabled=device == "cuda"):
            result = model.loss(batch, weights, typed=(positions, torch.full_like(positions, 2), keys))
        part = slice(skipped, None)
        correct, losses = result["correct"][:, part].double(), result["loss"][:, part].double()
        usable = result["typed_usable"]
        totals += torch.stack([
            correct.sum(), torch.tensor(correct.numel(), device=device), losses.sum(),
            sizes[batch["next"][:, part]].double().sum(),
            result["typed_correct"].double().sum(), usable.sum(),
        ])
    t = totals.tolist()
    return {"top1": t[0] / t[1], "loss": t[2] / t[1], "bits": t[2] / t[3] / math.log(2), "typed": t[4] / max(t[5], 1)}


@torch.no_grad()
def evaluate_examples(model, examples, count, device, weights=None, size=8):
    """How well what was to be written is predicted, with and without the
    notes: what the notes are worth."""
    picks = np.linspace(0, examples.count - 1, min(count, examples.count)).astype(np.int64)
    parts = []
    for notes in (True, False):
        totals = torch.zeros(3, dtype=torch.float64, device=device)
        for at in range(0, len(picks), size):
            batch = to_batch(examples.rows(picks[at : at + size], notes), device)
            with torch.autocast(device, dtype=torch.bfloat16, enabled=device == "cuda"):
                result = model.loss(batch, weights)
            aim = batch["aim"]
            totals += torch.stack([
                (result["correct"] & aim).sum(), aim.sum(), (result["loss"] * aim).double().sum(),
            ])
        correct, tokens, loss = totals.tolist()
        parts.append(f"{'with' if notes else 'without'} notes top-1 {correct / max(tokens, 1):.4f} loss {loss / max(tokens, 1):.4f}")
    return ", ".join(parts)


def report(result):
    return (
        f"top-1 {result['top1']:.4f} loss {result['loss']:.4f} ({result['bits']:.3f} bits a byte; "
        f"with 2 typed {result['typed']:.4f})"
    )


class Cooler:
    """Rests between steps so that the graphics card stays at or below a
    temperature: 65 degrees unless a file names another limit. The file is
    read again every few steps, so the limit can change while training.
    There is always a limit: a loud card disturbs the people near it."""

    DEFAULT = 65.0

    def __init__(self, path=None):
        self.path, self.rest, self.steps, self.limit, self.heat = path, 0.0, 0, self.DEFAULT, None

    def pause(self):
        """Rest after a step; the seconds rested."""
        self.steps += 1
        if self.steps % 5 == 0:
            self.limit = self.DEFAULT
            if self.path:
                try:
                    self.limit = min(float(open(self.path).read().split()[0]), 90.0)
                except (OSError, ValueError, IndexError):
                    pass
            try:
                self.heat = float(subprocess.run(
                    ["nvidia-smi", "--query-gpu=temperature.gpu", "--format=csv,noheader,nounits"],
                    capture_output=True, text=True, timeout=10,
                ).stdout.split()[0])
            except (OSError, ValueError, IndexError, subprocess.SubprocessError):
                self.heat = None
            if self.heat is None:
                # Not knowing the heat, go gently.
                self.rest = max(self.rest, 0.5)
            else:
                # Rests grow quickly while it is too warm, shrink while there is room.
                over = self.heat - self.limit + 1
                self.rest = min(max(self.rest + (0.15 if over > 0 else 0.02) * over, 0.0), 5.0)
                if self.heat >= self.limit + 3:
                    # Well over: cool down before going on.
                    time.sleep(10.0)
        if self.rest > 0:
            time.sleep(self.rest)
        return self.rest


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("directory")
    parser.add_argument("--out", required=True)
    parser.add_argument("--minutes", type=float, default=420.0, help="time for general training")
    parser.add_argument("--tune", type=float, default=60.0, help="time for tuning to completion afterwards")
    parser.add_argument("--batch", type=int, default=16)
    parser.add_argument("--rate", type=float, default=1.0e-3)
    parser.add_argument("--width", type=int, default=384)
    parser.add_argument("--layers", type=int, default=10)
    parser.add_argument("--heads", type=int, default=8)
    parser.add_argument("--experts", type=int, default=1, help="sparse experts per feed-forward layer (1: dense)")
    parser.add_argument("--top", type=int, default=2, help="experts each position uses")
    parser.add_argument("--expert-width", type=int, default=768, help="inner width of each expert")
    parser.add_argument("--checkpoint", help="file to save progress to, and to resume from when it exists")
    parser.add_argument(
        "--start", help="begin with the weights of this checkpoint and a new optimizer (when not resuming)",
    )
    parser.add_argument(
        "--optimizer", choices=("muon", "adamw"), default="muon",
        help="muon uses AdamW for what is not a layer's matrix",
    )
    parser.add_argument(
        "--examples", action="append", default=[], metavar="NAME=SHARE",
        help="share of batches taken from NAME.ex in the directory; NAME-valid.ex is measured on",
    )
    parser.add_argument("--steps", type=int, help="stop after this many steps, for trying things out")
    parser.add_argument("--evaluate", type=int, default=1000, help="windows measured at the end")
    parser.add_argument("--cpu", action="store_true", help="do not use the graphics card")
    parser.add_argument(
        "--cool",
        help="file holding the highest temperature of the graphics card in degrees (65 without it); rests do not count as training time",
    )
    parser.add_argument("--vectors", help="write test vectors for the editor's implementation")
    parser.add_argument("--kd", help="teacher labels (kd.bin from teacher_vtcomplete_inline.py)")
    parser.add_argument("--kd-share", type=float, default=0.5, help="share of batches cut where the teacher labelled")
    parser.add_argument("--kd-weight", type=float, default=1.0, help="weight of the teacher's targets beside the text's")
    parser.add_argument(
        "--novelty", type=float, default=0.0,
        help="extra weight of positions where copying the text in view would be wrong (half of it where nothing could be copied)",
    )
    arguments = parser.parse_args()

    device = "cuda" if torch.cuda.is_available() and not arguments.cpu else "cpu"
    torch.manual_seed(0)
    torch.backends.cuda.matmul.allow_tf32 = True
    directory = arguments.directory
    merges_blob = open(f"{directory}/subwords.bin", "rb").read()
    spellings = read_subwords(merges_blob)
    vocabulary = len(spellings)
    to_device = lambda array: torch.from_numpy(array).to(device)
    keys = torch.stack([to_device(prefix_keys(spellings, count)) for count in range(5)])
    sizes = to_device(np.array([max(len(text), 1) for text in spellings], dtype=np.float32))
    spaced = to_device(np.array([text[:1] in (b" ", b"\n") for text in spellings]))
    # How much typing each answer saves: its length, within limits.
    saving = 0.5 + sizes.clamp(max=12) / 6
    streams = {name: np.memmap(f"{directory}/{name}.tok", dtype=TOKEN, mode="r") for name in ("train", "valid", "unseen")}
    data = {name: Data(tokens, device) for name, tokens in streams.items()}
    examples, measured = [], {}
    for entry in arguments.examples:
        name, share = entry.rsplit("=", 1)
        examples.append((Examples(f"{directory}/{name}.ex"), float(share)))
        measured[name] = Examples(f"{directory}/{name}-valid.ex")
        print(f"{name}: {examples[-1][0].count} examples, {measured[name].count} to measure on", flush=True)
    assert sum(share for _, share in examples) < 1, "no share is left for ordinary text"
    train = data["train"]
    if arguments.kd:
        labelled = train.attach_kd(arguments.kd, arguments.kd_share)
        print(f"teacher labels: {labelled} chunks", flush=True)
    print(
        f"{device}: {vocabulary} tokens, {train.count} training, {data['valid'].count} validation "
        f"and {data['unseen'].count} unseen-language tokens",
        flush=True,
    )

    model = Model(
        vocabulary, arguments.width, arguments.layers, arguments.heads,
        experts=arguments.experts, top=min(arguments.top, arguments.experts), expert_width=arguments.expert_width,
    ).to(device)
    print(f"{sum(p.numel() for p in model.parameters())} weights", flush=True)
    optimizers = make_optimizers(model, arguments.optimizer, arguments.rate)
    general, tuning = arguments.minutes * 60, arguments.tune * 60
    step, spent = 0, 0.0
    # Weights as general training left them, before tuning narrowed them to
    # completion. A later run can `--start` from these.
    before_tuning = arguments.checkpoint and arguments.checkpoint + ".general"

    def save(path):
        torch.save({
            "model": model.state_dict(), "optimizers": [part.state_dict() for part in optimizers],
            "method": arguments.optimizer, "step": step, "spent": time.time() - started,
        }, path + ".new")
        os.replace(path + ".new", path)

    if arguments.checkpoint and os.path.exists(arguments.checkpoint):
        saved = torch.load(arguments.checkpoint, map_location=device)
        assert saved.get("method") == arguments.optimizer, "the checkpoint was made with another optimizer"
        model.load_state_dict(saved["model"])
        for part, state in zip(optimizers, saved["optimizers"]):
            part.load_state_dict(state)
        step, spent = saved["step"], saved["spent"]
        print(f"resumed from {arguments.checkpoint} at step {step}, {spent / 60:.1f} min", flush=True)
    elif arguments.start:
        # Only the weights: what another optimizer gathered is of no use.
        saved = torch.load(arguments.start, map_location=device)
        model.load_state_dict(saved["model"])
        print(f"started from {arguments.start}", flush=True)
    del streams
    first_step = step
    saved_general = not before_tuning or spent >= general
    feed = Feed(train, examples, arguments.batch, seed=1 + step)
    started = time.time() - spent
    running, running_typed, last_saved = 0.0, 0.0, time.time()
    tokens_read = 0
    cooler = Cooler(arguments.cool if device == "cuda" else None)
    while True:
        elapsed = time.time() - started
        if elapsed >= general + tuning or (arguments.steps and step >= first_step + arguments.steps):
            break
        tune = elapsed >= general
        if tune and not saved_general:
            save(before_tuning)
            saved_general = True
        if tune:
            share = (elapsed - general) / tuning
            rate = arguments.rate * (0.01 + 0.14 * 0.5 * (1 + math.cos(math.pi * share)))
        else:
            # Warmed up anew at the start of every run.
            rate = arguments.rate * min(1.0, (step - first_step + 1) / 1500) * (
                0.05 + 0.95 * 0.5 * (1 + math.cos(math.pi * elapsed / general))
            )
        for part in optimizers:
            for group in part.param_groups:
                group["lr"] = rate
        batch = to_batch(feed.next(), device, language_dropout=0.25)
        learn = batch["learn"]
        tokens_read += batch["tokens"].numel()
        with torch.autocast(device, dtype=torch.bfloat16, enabled=device == "cuda"):
            if tune:
                # Random scored positions, each asked with one to three bytes
                # of the word typed (a space or line end before it counts too).
                # Where more is to be learned, more is asked.
                picked = learn * (learn >= learn.amax(1, keepdim=True)) + 1e-6
                positions = torch.multinomial(picked, min(96, learn.shape[1]))
                answer = batch["next"].gather(1, positions)
                lengths = torch.randint(1, 4, positions.shape, device=device) + spaced[answer].long()
                result = model.loss(batch, model.as_stored(), typed=(positions, lengths, keys))
            else:
                result = model.loss(batch)
        novelty = None
        if arguments.novelty > 0:
            kinds = copy_kinds(batch["tokens"], batch["next"], batch["at"])
            novelty = torch.tensor([1.0, 1.0 + arguments.novelty, 1.0 + arguments.novelty / 2], device=device)[kinds]
        if tune:
            weight = saving[batch["next"]] * learn
        else:
            # General training learns from the start of a window as well.
            weight = learn if "aim" in batch else torch.ones_like(learn)
        if novelty is not None:
            weight = weight * novelty
        loss = (result["loss"] * weight).sum() / weight.sum().clamp(min=1e-6)
        if tune:
            usable = result["typed_usable"] & (learn.gather(1, positions) > 0)
            typed_loss = (result["typed_loss"] * usable).sum() / usable.sum().clamp(min=1)
            running_typed += float(typed_loss.detach())
            loss = loss + 0.5 * typed_loss
        if "kd_loss" in result:
            usable = result["kd_usable"]
            if usable.any():
                loss = loss + arguments.kd_weight * result["kd_loss"].sum() / usable.sum()
        if model.aux is not None:
            loss = loss + model.aux
        model.zero_grad(set_to_none=True)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        for part in optimizers:
            part.step()
        running += float(loss.detach())
        step += 1
        if device == "cuda":
            started += cooler.pause()
        if step % 50 == 0 and step % 500 != 0:
            # A short sign of progress between the full reports.
            left = max(general + tuning - elapsed, 0) / 60
            print(
                f"step {step}  {elapsed / 60:.1f} min  {'tune' if tune else 'general'}  loss {float(loss.detach()):.3f}"
                f"{f'  {cooler.heat:.0f} C' if cooler.heat is not None else ''}  {left:.0f} compute min left",
                flush=True,
            )
        if step % 500 == 0:
            weights = model.as_stored() if tune else None
            valid = evaluate(model, data["valid"], 96, keys, sizes, weights)
            unseen = evaluate(model, data["unseen"], 48, keys, sizes, weights)
            print(
                f"step {step}  {elapsed / 60:.1f} min  {'tune' if tune else 'general'}  train loss {running / 500:.3f}"
                f"{f'  {cooler.heat:.0f} C (limit {cooler.limit:.0f}), resting {cooler.rest:.2f} s a step' if cooler.heat is not None else ''}"
                f"{f' typed {running_typed / 500:.3f}' if tune else ''}\n  valid  {report(valid)}\n  unseen {report(unseen)}",
                flush=True,
            )
            for name, part in measured.items():
                print(f"  {name}: {evaluate_examples(model, part, 192, device, weights)}", flush=True)
            running, running_typed = 0.0, 0.0
        if arguments.checkpoint and time.time() - last_saved > 900:
            save(arguments.checkpoint)
            last_saved = time.time()
    feed.stop()
    print(
        f"{step} steps, {tokens_read / max(time.time() - started - spent, 1):.0f} tokens a second, "
        f"{torch.cuda.max_memory_allocated() / 2**30 if device == 'cuda' else 0:.1f} GiB at most",
        flush=True,
    )
    if arguments.checkpoint:
        save(arguments.checkpoint)

    stored, restored = model.stored()
    count = arguments.evaluate
    for name in ("valid", "unseen"):
        full = evaluate(model, data[name], count, keys, sizes)
        compact = evaluate(model, data[name], count, keys, sizes, restored)
        print(f"final {name}\n  trained   {report(full)}\n  as stored {report(compact)}")
        print(f"  without the text below: {report(evaluate(model, data[name], count, keys, sizes, restored, below=0))}")
    for name, part in measured.items():
        print(f"final {name}: {evaluate_examples(model, part, 4 * count, device, restored)}", flush=True)

    with open(arguments.out, "wb") as out:
        # Only a model with experts is written so that it reads notes.
        assert model.experts > 1, "a dense model cannot read notes"
        out.write(MAGIC_NOTES)
        out.write(merges_blob)
        out.write(struct.pack("<IIIIII", arguments.width, arguments.layers, arguments.heads, WINDOW, NOTES, BELOW))
        out.write(struct.pack("<IIII", TOTAL, model.experts, model.top, model.expert_width))
        for name in model.order():
            scale, values = stored[name]
            if scale == "experts":
                for part_scale, part in values:
                    out.write(struct.pack("<f", part_scale))
                    out.write(part.tobytes())
                continue
            if scale is not None:
                out.write(struct.pack("<f", scale))
            out.write(values.tobytes())
    print(f"wrote {arguments.out}")

    if arguments.vectors:
        # A few contexts with the stored model's own answers, for checking
        # that the editor's implementation computes the same function. A
        # context is the notes, the text below, then the window, each token
        # with its mark of how it came to stand there.
        valid = data["valid"]
        torch.backends.cuda.matmul.allow_tf32 = False  # Exact answers to compare with.
        starts = np.linspace(MARGIN, valid.count - 2 * MARGIN, 5).astype(np.int64)
        cases = [
            (0, below, valid.rows(np.array([start]), np.random.default_rng(5), below, size))
            for start, (size, below) in zip(starts, [(120, BELOW), (120, 40), (120, 0), (TOTAL - BELOW, BELOW), (WINDOW, 0)])
        ]
        for part in measured.values():
            for pick in np.linspace(0, part.count - 1, 4).astype(np.int64):
                noted, below = part.numbers[part.index[pick]], part.numbers[part.index[pick] + 1]
                cases.append((int(noted), int(below), part.rows(np.array([pick]))))
        with open(arguments.vectors, "wb") as out:
            out.write(struct.pack("<I", len(cases)))
            for noted, below, rows in cases:
                batch = to_batch(rows, device)
                # Only the last position's answer is compared.
                size = batch["tokens"].shape[1]
                batch["at"] = torch.full((1, 1), size - 1, device=device)
                with torch.no_grad():
                    scores = model.forward(batch, restored)
                joint = scores[0, -1].double().softmax(-1)
                out.write(struct.pack("<IIII", noted, below, size - noted - below, int(batch["language"][0])))
                out.write(batch["tokens"][0].cpu().numpy().astype("<u2").tobytes())
                out.write(batch["origin"][0].cpu().numpy().astype(np.uint8).tobytes())
                out.write(joint.cpu().numpy().astype("<f4").tobytes())
        print(f"wrote {arguments.vectors}")


if __name__ == "__main__":
    main()
