// Sent to the renderer only for a search. Match the original string so that
// skipped layout breaks and Unicode case folding never shift the offsets.
(value, query, context, offset, limit, maxMatches = 20) => {
  const chars = Array.from(query.replace(/[\u200b\u00ad]/g, ''));
  if (!chars.length) throw Error('Empty search');
  const pattern = chars.map(c => c.replace(/[.*+?^${}()[\]\\]/g, '\\$&')).join('[\u200b\u00ad]*');
  const re = new RegExp(pattern, 'giu');
  re.lastIndex = offset;
  const matches = [];
  let hitCount = 0;
  let next = null;
  let prevEnd = -1;
  const cutMark = (start, end) => {
    const before = start > 0 && value[start - 1] !== '\n' && value[start] !== '\n';
    const after = end < value.length && value[end - 1] !== '\n' && value[end] !== '\n';
    return before || after ? (before && after ? 'both' : before ? 'start' : 'end') : undefined;
  };
  for (let hit; (hit = re.exec(value));) {
    if (hit.index < offset) continue; // offset inside a surrogate pair
    const length = hit[0].length;
    if (hitCount === maxMatches) {
      next = hit.index;
      break;
    }
    const prev = matches.length ? matches[matches.length - 1] : null;
    const padding = Math.min(context, Math.floor(Math.max(0, limit - length) / 2));
    let start = Math.max(0, hit.index - padding);
    let end = Math.min(value.length, re.lastIndex + padding);
    if (start < hit.index && /[\udc00-\udfff]/.test(value[start])) start++;
    if (end > re.lastIndex && /[\ud800-\udbff]/.test(value[end - 1])) end--;
    if (prev && start < prevEnd) {
      const extra = Math.max(0, end - prevEnd);
      if (extra > limit) {
        next = hit.index;
        break;
      }
      if (end > prevEnd) {
        prevEnd = end;
        prev.text = value.slice(prev.start, prevEnd);
        const cut = cutMark(prev.start, prevEnd);
        if (cut) prev.cut = cut; else delete prev.cut;
        limit -= extra;
      }
      prev.merged_matches = (prev.merged_matches ?? 1) + 1;
      hitCount++;
      continue;
    }
    if (length > limit) {
      if (!matches.length) throw Error('Match exceeds the text budget. Increase limit or shorten find.');
      next = hit.index;
      break;
    }
    const match = {offset:hit.index, length, start, text:value.slice(start, end)};
    // Say when the excerpt stops inside a line, so half a sentence never reads as whole.
    const cut = cutMark(start, end);
    if (cut) match.cut = cut;
    matches.push(match);
    prevEnd = end;
    hitCount++;
    limit -= end - start;
  }
  return {matches, total:value.length, next};
}