// The address an agent reads back after a wait. The fragment stays, because it is often
// what the agent asked for. A query can carry personal data, so say it was left out.
href => {
  const [page, ...rest] = href.split('#');
  const hash = rest.join('#');
  const url = page.split('?')[0] + (hash ? '#' + hash.split('?')[0] : '');
  return url === href || url + '#' === href ? {url} : {url, query_removed:true};
}
