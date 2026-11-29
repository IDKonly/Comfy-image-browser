// Tag/path tokenization helpers for the Wildcard Workshop. NOTE: the split variants are
// intentionally distinct (line-only vs comma-only vs both) and must not be merged — see
// the per-call-site usage.

/** Basename of a path (last segment after a forward or back slash). */
export const basename = (p: string): string | undefined => p.split(/[\\/]/).pop();

/** Split on commas OR newlines, trim, drop empties. */
export const splitCommaOrNewline = (input: string): string[] =>
  input.split(/[,\n]/).map(s => s.trim()).filter(s => s);

/** Split on newlines only, trim, drop empties. */
export const splitLines = (input: string): string[] =>
  input.split('\n').map(s => s.trim()).filter(s => s);

/** Split on commas, trim, drop empties. */
export const splitCommaTrimNonEmpty = (input: string): string[] =>
  input.split(',').map(s => s.trim()).filter(Boolean);

/** Remove unbalanced leading `{` or trailing `}` from a tag string (mirrors `comfy_core::paths::remove_unbalanced_braces`). */
export const removeUnbalancedBraces = (s: string): string => {
  const trimmed = s.trim();
  if (!trimmed) return '';
  const chars = Array.from(trimmed);
  for (;;) {
    let openCount = 0;
    let closeCount = 0;
    for (const c of chars) {
      if (c === '{') openCount++;
      else if (c === '}') closeCount++;
    }
    if (openCount === closeCount) break;
    let changed = false;
    if (openCount > closeCount && chars[0] === '{') {
      chars.shift();
      changed = true;
    } else if (closeCount > openCount && chars[chars.length - 1] === '}') {
      chars.pop();
      changed = true;
    }
    if (!changed) break;
  }
  return chars.join('').trim();
};

const isControlChar = (ch: string): boolean => {
  const code = ch.charCodeAt(0);
  return code < 0x20 || code === 0x7f;
};

/** True when `rest` immediately after `<` starts a `<3` heart emoticon rather than a syntax token. */
const isHeartEmoticonAfterLt = (rest: string): boolean =>
  /^3(?:$|[,.!?)~\s\x00-\x1f\x7f])/.test(rest);

/**
 * Decompose a generation prompt into tags, matching `comfy_core::paths::split_prompt_tags`:
 * splits on `,` and control characters, isolates balanced `<...>` tokens on the same line
 * (preserving internal commas like `<lora:foo,bar:1.0>`), keeps `<3` emoticons and unclosed
 * `<` literal, trims, balances edge braces, and drops empties.
 */
export const splitPromptTags = (prompt: string): string[] => {
  const out: string[] = [];
  let buf = '';

  const pushBuf = () => {
    if (buf.length > 0) {
      const cleaned = removeUnbalancedBraces(buf);
      if (cleaned.length > 0) out.push(cleaned);
      buf = '';
    }
  };

  for (let i = 0; i < prompt.length; i++) {
    const ch = prompt[i];
    if (ch === ',' || isControlChar(ch)) {
      pushBuf();
    } else if (ch === '<') {
      const rest = prompt.slice(i + 1);
      let closeRel = -1;
      if (!isHeartEmoticonAfterLt(rest)) {
        for (let j = 0; j < rest.length; j++) {
          const nc = rest[j];
          if (nc === '>') {
            closeRel = j;
            break;
          }
          if (nc === '<' || nc === '\r' || nc === '\n' || isControlChar(nc)) {
            break;
          }
        }
      }
      if (closeRel >= 0) {
        pushBuf();
        const token = prompt.slice(i, i + 1 + closeRel + 1);
        i = i + 1 + closeRel;
        const cleaned = removeUnbalancedBraces(token);
        if (cleaned.length > 0) out.push(cleaned);
      } else {
        buf += '<';
      }
    } else {
      buf += ch;
    }
  }
  pushBuf();
  return out;
};

/**
 * Whether a tag is generator syntax rather than a describing tag — `<lora:name:1.0>`,
 * `<embedding:foo>`, and friends. Mirrors `comfy_core::paths::is_prompt_syntax_token`.
 * Requires length > 2 so `"<>"` and `"<3"` return `false`.
 */
export const isPromptSyntaxToken = (tag: string): boolean => {
  const t = tag.trim();
  return t.length > 2 && t.startsWith('<') && t.endsWith('>');
};

/** Set-union of two string lists, preserving first-seen order. */
export const uniqueMerge = (existing: string[], incoming: string[]): string[] =>
  Array.from(new Set([...existing, ...incoming]));
