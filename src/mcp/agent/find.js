// Sent to the renderer only for a search. Match the original string so that
// skipped layout breaks and Unicode case folding never shift the offsets.
(value, query, context, offset, limit, maxMatches = 20) => {
  const chars = Array.from(query.replace(/[\u200b\u00ad]/g, ''));
  if (!chars.length) throw Error('Empty search');
  const pattern = chars.map(c => c.replace(/[.*+?^${}()[\]\\]/g, '\\$&')).join('[\u200b\u00ad]*');
  const re = new RegExp(pattern, 'giu');
  re.lastIndex = offset;
  const matches = [];
  let next = null;
  for (let hit; (hit = re.exec(value));) {
    if (hit.index < offset) continue; // offset inside a surrogate pair
    const length = hit[0].length;
    if (matches.length === maxMatches || length > limit) {
      if (!matches.length) throw Error('Match exceeds the text budget. Increase limit or shorten find.');
      next = hit.index;
      break;
    }
    const padding = Math.min(context, Math.floor((limit - length) / 2));
    let start = Math.max(0, hit.index - padding);
    let end = Math.min(value.length, re.lastIndex + padding);
    if (start < hit.index && /[\udc00-\udfff]/.test(value[start])) start++;
    if (end > re.lastIndex && /[\ud800-\udbff]/.test(value[end - 1])) end--;
    const match = {offset:hit.index, length, start, text:value.slice(start, end)};
    // Say when the excerpt stops inside a line, so half a sentence never reads as whole.
    const before = start > 0 && value[start - 1] !== '\n' && value[start] !== '\n';
    const after = end < value.length && value[end] !== '\n' && value[end - 1] !== '\n';
    if (before || after) match.cut = before && after ? 'both' : before ? 'start' : 'end';
    matches.push(match);
    limit -= end - start;
  }
  return {matches, total:value.length, next};
}
