// Keeps the longest prefix whose encoded result fits in maxBytes.
(text, maxBytes) => {
  const encoder = new TextEncoder();
  const fits = end => encoder.encode(JSON.stringify({value:text.slice(0,end),truncated:end<text.length})).length <= maxBytes;
  let end = Math.min(text.length, maxBytes);
  if (!fits(end)) {
    let low = 0;
    while (end - low > 1) {
      const middle = (low + end) >> 1;
      if (fits(middle)) low = middle; else end = middle;
    }
    end = low;
  }
  const last = text.charCodeAt(end - 1);
  if (last >= 0xD800 && last <= 0xDBFF) --end;
  return {value:text.slice(0,end),truncated:end<text.length};
}
