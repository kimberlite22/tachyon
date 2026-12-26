value => value.replace(/https?:\/\/[^\s?"<>]+\?[^\s"<>]*/gi, url => url.split('?')[0] + '?[masked]')
  .replace(/[\w.%+-]{1,64}@[\w.-]{1,255}\.[a-z]{2,63}\b/gi, '[email]')
