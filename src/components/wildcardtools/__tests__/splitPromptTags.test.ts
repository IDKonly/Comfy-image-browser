import { describe, it, expect } from 'vitest';
import {
  splitPromptTags,
  isPromptSyntaxToken,
  removeUnbalancedBraces,
} from '../utils';

describe('splitPromptTags & isPromptSyntaxToken (Rust comfy_core::paths parity)', () => {
  it('isolates adjacent <lora:...> without separating space or comma', () => {
    expect(splitPromptTags('white sports bra<lora:style:0.8>')).toEqual([
      'white sports bra',
      '<lora:style:0.8>',
    ]);
  });

  it('preserves <3 emoticon while isolating subsequent <lora:...> tokens (E2E-M3 test_edge_02)', () => {
    const prompt = '1girl, <3, white sports bra<lora:style:0.8> <3 <lora:second:1.0>';
    const tags = splitPromptTags(prompt);
    expect(tags).toEqual([
      '1girl',
      '<3',
      'white sports bra',
      '<lora:style:0.8>',
      '<3',
      '<lora:second:1.0>',
    ]);
    expect(isPromptSyntaxToken('<3')).toBe(false);
    expect(isPromptSyntaxToken('<lora:style:0.8>')).toBe(true);
    expect(isPromptSyntaxToken('<lora:second:1.0>')).toBe(true);
  });

  it('preserves internal commas inside balanced <...> syntax tokens', () => {
    expect(splitPromptTags('1girl, <lora:foo,bar:1.0>, smile')).toEqual([
      '1girl',
      '<lora:foo,bar:1.0>',
      'smile',
    ]);
  });

  it('splits on newlines and control characters while ignoring unclosed < across lines', () => {
    expect(splitPromptTags('1girl\nwhite sports bra<lora:style:0.8>\r\n<unclosed')).toEqual([
      '1girl',
      'white sports bra',
      '<lora:style:0.8>',
      '<unclosed',
    ]);
  });

  it('guards "<>" and "<3" in isPromptSyntaxToken and balances edge braces', () => {
    expect(isPromptSyntaxToken('<>')).toBe(false);
    expect(isPromptSyntaxToken('  <>  ')).toBe(false);
    expect(isPromptSyntaxToken('<3')).toBe(false);
    expect(isPromptSyntaxToken('<embedding:neg>')).toBe(true);
    expect(removeUnbalancedBraces('{{tag}')).toBe('{tag}');
    expect(removeUnbalancedBraces('tag}')).toBe('tag');
  });

  it('trims exposed whitespace between nested unbalanced outer braces (FA5 test_edge_02)', () => {
    const balancedRight = removeUnbalancedBraces('{{tag}, tag}}, a { b } }');
    expect(balancedRight).toBe('{{tag}, tag}}, a { b');
    expect(balancedRight.match(/\{/g)?.length).toBe(balancedRight.match(/\}/g)?.length);

    const balancedLeft = removeUnbalancedBraces('{ { a { b }');
    expect(balancedLeft).toBe('a { b }');
    expect(balancedLeft.match(/\{/g)?.length).toBe(balancedLeft.match(/\}/g)?.length);
  });
});
