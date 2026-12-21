/* UlyReader lightweight, dependency-free syntax highlighter for EPUB code blocks.
   EPUB code is sanitized HTML (pre/code) and often ships without language classes,
   so we detect common languages from classes or content and color a small set of
   GitHub-like token roles. Token text is inserted via textContent only; no book
   HTML is ever evaluated or injected. */

const MAX_BLOCKS = 400;
const MAX_BLOCK_CHARS = 200000;
const MAX_TOTAL_CHARS = 800000;

const words = (text) => new Set(text.trim().split(/\s+/).filter(Boolean));

const LITERALS = words('true false null nil none undefined nan inf infinity');

const KEYWORDS = {
  js: words(`async await break case catch class const continue debugger default delete do else
    export extends finally for from function if import in instanceof let new of return static super
    switch this throw try typeof var void while with yield`),
  ts: words(`abstract as asserts async await break case catch class const constructor continue
    declare default delete do else enum export extends finally for from function get if implements
    import in infer instanceof interface is keyof let module namespace never new number object of
    private protected public readonly return satisfies set static string super switch symbol this
    throw try type typeof undefined unique unknown var void while with yield bigint boolean any`),
  rust: words(`as async await break const continue crate dyn else enum extern false fn for if impl
    in let loop match mod move mut pub ref return self Self static struct super trait true type
    unsafe use where while`),
  python: words(`and as assert async await break class continue def del elif else except finally for
    from global if import in is lambda nonlocal not or pass raise return try while with yield match
    case self cls`),
  go: words(`break case chan const continue default defer else fallthrough for func go goto if import
    interface map package range return select struct switch type var`),
  java: words(`abstract assert boolean break byte case catch char class const continue default do
    double else enum extends final finally float for goto if implements import instanceof int
    interface long native new package private protected public record return sealed short static
    strictfp super switch synchronized this throw throws transient try var void volatile while
    permits yield`),
  csharp: words(`abstract as async await base bool break byte case catch checked class const continue
    decimal default delegate do double else enum event explicit extern false finally fixed float for
    foreach goto if implicit in int interface internal is lock long namespace new null object operator
    out override params private protected public readonly ref return sbyte sealed short sizeof
    stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe
    ushort using var virtual void volatile while get set init record`),
  c: words(`auto bool break case char class const constexpr continue default delete do double else
    enum explicit extern float for friend goto if inline int long mutable namespace new noexcept
    nullptr operator override private protected public register reinterpret_cast return short signed
    sizeof static struct switch template this throw try typedef typename union unsigned using
    virtual void volatile while`),
  swift: words(`as async await break case catch class continue default defer deinit do else enum
    extension fallthrough fileprivate final for func guard if import in init inout internal is let
    mutating nil open operator override private protocol public repeat rethrows return self Self
    static struct subscript super switch throw throws try typealias var where while`),
  kotlin: words(`abstract as break by catch class companion const constructor continue crossinline data
    do else enum expect external final finally for fun get if import in infix init inline inner
    interface internal is lateinit noinline object open operator out override package private
    protected public reified return sealed set super suspend tailrec this throw try typealias val
    var vararg when where while`),
  scala: words(`abstract case catch class def do else extends final finally for forSome if implicit
    import lazy match new object override package private protected return sealed self super this
    throw trait try type val var while with yield`),
  php: words(`abstract and array as break callable case catch class clone const continue declare
    default die do echo else elseif empty enddeclare endfor endforeach endif endswitch endwhile eval
    exit extends final finally fn for foreach function global goto if implements include
    include_once instanceof insteadof interface isset list match namespace new or print private
    protected public readonly require require_once return static switch throw trait try unset use
    var while xor yield`),
  ruby: words(`alias and begin break case class def defined? do else elsif end ensure for if in
    module next not or redo rescue retry return self super then undef unless until when while yield
    attr_accessor attr_reader attr_writer include extend require require_relative`),
  lua: words(`and break do else elseif end false for function goto if in local nil not or repeat
    return then true until while`),
  r: words(`break else for function if in next repeat return while library require TRUE FALSE
    NULL NA Inf NaN`),
  dart: words(`abstract as assert async await break case catch class const continue covariant default
    deferred do dynamic else enum export extends extension external factory final finally for
    Function get hide if implements import in interface is late library mixin new on operator part
    required rethrow return set show static super switch sync this throw try typedef var void
    while with yield`),
  sql: words(`add all alter and any as asc begin between by case check column commit constraint
    create cross database default delete desc distinct drop else end exists foreign from full group
    having in index inner insert into is join key left like limit not null offset on or order outer
    primary references returning right rollback select set table then transaction union unique
    update values view when where with`),
  shell: words(`if then else elif fi for while until do done case esac in function return exit
    export local readonly source alias unset test time select`),
};

KEYWORDS.plain = words(`
  and as async await break case catch char class const continue default def del delete do double
  else elif else enum export extends false finally float fn for from func function if impl import
  in int interface is lambda let long loop match mod mut new nil none not null or package pass
  private protected pub public range return self short signed sizeof static struct super switch
  this throw trait true try type typedef typeof union unsigned use var void while with yield
`);

const CONFIGS = {
  javascript: {
    keywords: KEYWORDS.js,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'", '`'],
    multilineBacktick: true,
  },
  typescript: {
    keywords: KEYWORDS.ts,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'", '`'],
    multilineBacktick: true,
  },
  rust: {
    keywords: KEYWORDS.rust,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
    directives: true,
    rustLifetimes: true,
    macros: true,
  },
  python: {
    keywords: KEYWORDS.python,
    lineComments: ['#'],
    blockComments: [],
    quotes: ['"', "'"],
    tripleQuotes: true,
    decorators: true,
  },
  go: {
    keywords: KEYWORDS.go,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'", '`'],
    multilineBacktick: true,
  },
  java: {
    keywords: KEYWORDS.java,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
    directives: true,
  },
  csharp: {
    keywords: KEYWORDS.csharp,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
    directives: true,
  },
  c: {
    keywords: KEYWORDS.c,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
    directives: true,
  },
  swift: {
    keywords: KEYWORDS.swift,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"'],
  },
  kotlin: {
    keywords: KEYWORDS.kotlin,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
  },
  scala: {
    keywords: KEYWORDS.scala,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
  },
  php: {
    keywords: KEYWORDS.php,
    lineComments: ['//', '#'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
    variables: true,
  },
  ruby: {
    keywords: KEYWORDS.ruby,
    lineComments: ['#'],
    blockComments: [],
    quotes: ['"', "'"],
    hashNeedsSpace: false,
  },
  lua: {
    keywords: KEYWORDS.lua,
    lineComments: ['--'],
    blockComments: [],
    quotes: ['"', "'"],
  },
  r: {
    keywords: KEYWORDS.r,
    lineComments: ['#'],
    blockComments: [],
    quotes: ['"', "'"],
  },
  dart: {
    keywords: KEYWORDS.dart,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'"],
  },
  sql: {
    keywords: KEYWORDS.sql,
    lineComments: ['--'],
    blockComments: [['/*', '*/']],
    quotes: ["'", '"', '`'],
    caseInsensitive: true,
  },
  shell: {
    keywords: KEYWORDS.shell,
    lineComments: ['#'],
    blockComments: [],
    quotes: ['"', "'"],
    hashNeedsSpace: true,
    variables: true,
    shellCommands: true,
    flags: true,
  },
  json: {
    keywords: new Set(),
    lineComments: [],
    blockComments: [],
    quotes: ['"'],
    stringKeys: true,
  },
  yaml: {
    keywords: new Set(),
    lineComments: ['#'],
    blockComments: [],
    quotes: ['"', "'"],
    hashNeedsSpace: true,
  },
  toml: {
    keywords: new Set(),
    lineComments: ['#'],
    blockComments: [],
    quotes: ['"', "'"],
    hashNeedsSpace: true,
  },
  plain: {
    keywords: KEYWORDS.plain,
    lineComments: ['//'],
    blockComments: [['/*', '*/']],
    quotes: ['"', "'", '`'],
    multilineBacktick: true,
  },
};

const CSS_VALUE_KEYWORDS = words(`absolute auto block bold border-box bottom center content-box
  currentColor dashed dotted fixed flex grid hidden inherit initial inline italic left none normal
  pointer relative right solid sticky stretch transparent unset visible wrap`);

const LANG_ALIASES = new Map([
  ['js', 'javascript'], ['javascript', 'javascript'], ['jsx', 'javascript'], ['mjs', 'javascript'],
  ['cjs', 'javascript'], ['node', 'javascript'],
  ['ts', 'typescript'], ['typescript', 'typescript'], ['tsx', 'typescript'],
  ['rs', 'rust'], ['rust', 'rust'],
  ['py', 'python'], ['python', 'python'], ['python3', 'python'],
  ['go', 'go'], ['golang', 'go'],
  ['java', 'java'], ['groovy', 'java'], ['jsp', 'java'],
  ['cs', 'csharp'], ['csharp', 'csharp'], ['c#', 'csharp'],
  ['c', 'c'], ['h', 'c'], ['cpp', 'c'], ['c++', 'c'], ['cc', 'c'], ['cxx', 'c'], ['hpp', 'c'],
  ['hxx', 'c'], ['objc', 'c'], ['objectivec', 'c'], ['objective-c', 'c'],
  ['swift', 'swift'],
  ['kt', 'kotlin'], ['kotlin', 'kotlin'],
  ['scala', 'scala'],
  ['php', 'php'],
  ['rb', 'ruby'], ['ruby', 'ruby'],
  ['lua', 'lua'],
  ['r', 'r'],
  ['dart', 'dart'],
  ['sql', 'sql'], ['mysql', 'sql'], ['postgresql', 'sql'], ['psql', 'sql'], ['sqlite', 'sql'],
  ['sh', 'shell'], ['bash', 'shell'], ['zsh', 'shell'], ['shell', 'shell'], ['console', 'shell'],
  ['shellsession', 'shell'], ['shell-session', 'shell'], ['terminal', 'shell'], ['fish', 'shell'],
  ['powershell', 'shell'], ['ps1', 'shell'],
  ['json', 'json'], ['jsonc', 'json'], ['json5', 'json'],
  ['yaml', 'yaml'], ['yml', 'yaml'],
  ['toml', 'toml'],
  ['html', 'markup'], ['xhtml', 'markup'], ['xml', 'markup'], ['svg', 'markup'],
  ['xaml', 'markup'], ['xsl', 'markup'], ['xslt', 'markup'], ['vue', 'markup'],
  ['css', 'css'], ['scss', 'css'], ['sass', 'css'], ['less', 'css'], ['stylus', 'css'],
]);

function normalizeLang(raw) {
  if (!raw) return null;
  const key = String(raw).trim().toLowerCase().replace(/^['"]|['"]$/g, '');
  return LANG_ALIASES.get(key) || null;
}

function languageFromElement(el) {
  if (!el || !el.classList) return null;
  for (const token of el.classList) {
    const lower = token.toLowerCase();
    const match = /^(?:language|lang|highlight-source|highlight|sourcecode|source-code|syntax|brush|code)-(.+)$/.exec(lower);
    if (match) {
      const lang = normalizeLang(match[1]);
      if (lang) return lang;
    }
    const direct = normalizeLang(lower);
    if (direct) return direct;
  }
  return null;
}

function looksLikeMarkup(s) {
  if (/^<\?xml\b/i.test(s) || /^<!doctype\s+html/i.test(s)) return true;
  if (!s.startsWith('<')) return false;
  return (
    /<\/[A-Za-z][\w:-]*\s*>/.test(s) ||
    /<[A-Za-z][\w:-]*[^<>]*\/>/.test(s) ||
    /<(?:html|head|body|div|span|p|pre|code|svg|a|img|br|ul|ol|li|table|section|article|script|style)\b[^>]*>/i.test(s)
  );
}

function looksLikeCss(s) {
  return /(?:^|\n)\s*(?:[.#]?[A-Za-z][\w-]*|@media|@supports)[^{}\n]*\{[^{}]*:[^{}]*\}/.test(s);
}

function inferLanguage(source) {
  const s = source.trimStart();
  if (!s) return 'plain';
  const firstLine = s.split('\n', 1)[0].trim();
  if (firstLine.startsWith('#!')) {
    if (/\b(?:python|python3)\b/.test(firstLine)) return 'python';
    if (/\bnode\b/.test(firstLine)) return 'javascript';
    if (/\b(?:ba|z|k|da)?sh\b|\bfish\b/.test(firstLine)) return 'shell';
  }
  if (looksLikeMarkup(s)) return 'markup';
  if ((s.startsWith('{') || s.startsWith('[')) && s.length <= 100000) {
    try {
      JSON.parse(s);
      return 'json';
    } catch (_err) {
      // Not strict JSON; fall through to language heuristics.
    }
  }
  if (/\b(?:fn\s+[A-Za-z_]\w*|let\s+mut\b|pub\s+fn\b|impl\b|println!|use\s+\w+::)/.test(s)) return 'rust';
  if (/(?:^|\n)\s*(?:pub\s+)?(?:async\s+)?fn\s+[A-Za-z_]\w*\s*\(/.test(s)) return 'rust';
  if (/(?:^|\n)\s*(?:def|class)\s+[A-Za-z_]\w*\s*(?:\([^)]*\))?\s*:/.test(s)) return 'python';
  if (/(?:^|\n)\s*(?:from\s+[\w.]+\s+)?import\s+[\w.]+/.test(s) && /:\s*(?:#.*)?$/m.test(s)) return 'python';
  if (/(?:^|\n)\s*package\s+main\b|(?:^|\n)\s*func\s+[A-Za-z_]\w*\s*\(/.test(s)) return 'go';
  if (
    /#include\s*[<"]|public\s+(?:static\s+)?(?:void|class|interface)\b|(?:^|\n)\s*int\s+main\s*\(/.test(s) ||
    /(?:^|\n)\s*(?:static\s+)?(?:void|int|char|float|double)\s+[A-Za-z_]\w*\s*\([^)]*\)\s*\{/.test(s)
  ) {
    return 'c';
  }
  if (/(?:^|\n)\s*import\s+java\.|(?:^|\n)\s*using\s+System\b|(?:^|\n)\s*namespace\s+\w+/.test(s)) return 'java';
  if (/(?:^|\n)\s*(?:export\s+)?(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=|=>|function\s+[A-Za-z_$]*\s*\(|console\.log\s*\(|import\s+.+\s+from\s+['"]/.test(s)) return 'javascript';
  if (/(?:^|\n)\s*(?:def|class)\s+[A-Za-z_]\w*/.test(s)) return 'python';
  if (looksLikeCss(s)) return 'css';
  if (/(?:^|\n)\s*(?:\$\s|sudo\s+)?(?:cargo|npm|yarn|pnpm|git|cd|ls|cat|mkdir|rm|cp|mv|curl|wget|brew|pip3?|python3?|node|echo|grep|sed|awk|chmod|export|source|docker|kubectl)\s/.test(s)) return 'shell';
  if (/(?:^|\n)\s*\[[^\]]+\]\s*$/.test(s) && /(?:^|\n)\s*[\w.-]+\s*=/.test(s)) return 'toml';
  if (/(?:^|\n)\s*(?:-\s+)?[\w.-]+:\s+\S/.test(s) && !/[;{}]/.test(s)) return 'yaml';
  if (/(?:^|\n)\s*(?:select|insert|update|delete|create|alter)\b/i.test(s)) return 'sql';
  return 'plain';
}

const IDENT_START = /[A-Za-z_$]/;
const IDENT_PART = /[A-Za-z0-9_$]/;
const DIGIT = /[0-9]/;

function updateLineStart(lineStart, text) {
  const nl = text.lastIndexOf('\n');
  if (nl >= 0) return !/[^\s]/.test(text.slice(nl + 1));
  return lineStart && !/[^\s]/.test(text);
}

function tokenizeGeneric(source, lang) {
  const cfg = CONFIGS[lang] || CONFIGS.plain;
  const tokens = [];
  let plain = '';
  let i = 0;
  const n = source.length;
  let lineStart = true;
  let cmdPos = true;

  const flush = () => {
    if (plain) {
      tokens.push({ text: plain });
      plain = '';
    }
  };
  const push = (type, text) => {
    if (!text) return;
    flush();
    tokens.push({ type, text });
  };
  const emit = (text) => {
    plain += text;
  };
  const scanQuoted = (start, quote) => {
    let j = start + 1;
    while (j < n) {
      const c = source[j];
      if (c === '\\') {
        j += 2;
        continue;
      }
      if (c === quote) return j + 1;
      if (c === '\n' && quote !== '`') return j;
      j += 1;
    }
    return n;
  };
  const scanTriple = (start, quote) => {
    const triple = quote + quote + quote;
    let j = start + 3;
    while (j < n) {
      if (source[j] === '\\') {
        j += 2;
        continue;
      }
      if (source.startsWith(triple, j)) return j + 3;
      j += 1;
    }
    return n;
  };
  const scanNumber = (start) => {
    let j = start;
    if (source[j] === '0' && /[xXbBoO]/.test(source[j + 1] || '')) {
      j += 2;
      while (j < n && /[0-9A-Fa-f_]/.test(source[j])) j += 1;
      while (j < n && /[A-Za-z0-9_]/.test(source[j])) j += 1;
      return j;
    }
    while (j < n && /[0-9_]/.test(source[j])) j += 1;
    if (source[j] === '.' && DIGIT.test(source[j + 1] || '')) {
      j += 1;
      while (j < n && /[0-9_]/.test(source[j])) j += 1;
    }
    if (/[eE]/.test(source[j] || '')) {
      let k = j + 1;
      if (source[k] === '+' || source[k] === '-') k += 1;
      if (DIGIT.test(source[k] || '')) {
        j = k + 1;
        while (j < n && /[0-9_]/.test(source[j])) j += 1;
      }
    }
    // Numeric suffixes such as f32, u8, n, L, ULL.
    let s = j;
    while (j < n && /[A-Za-z]/.test(source[j])) j += 1;
    if (j > s) {
      while (j < n && DIGIT.test(source[j])) j += 1;
    }
    return j;
  };

  while (i < n) {
    const ch = source[i];

    if (/\s/.test(ch)) {
      let j = i + 1;
      while (j < n && /\s/.test(source[j])) j += 1;
      const text = source.slice(i, j);
      emit(text);
      lineStart = updateLineStart(lineStart, text);
      if (cfg.shellCommands && /\n/.test(text)) cmdPos = true;
      i = j;
      continue;
    }

    // Rust lifetimes ('a, 'static) are not char literals; keep them as
    // variable-colored tokens while real char literals remain strings.
    if (cfg.rustLifetimes && ch === "'") {
      const isCharLiteral = source[i + 1] === '\\' || source[i + 2] === "'";
      if (!isCharLiteral) {
        let j = i + 1;
        while (j < n && IDENT_PART.test(source[j])) j += 1;
        if (j > i + 1) {
          push('variable', source.slice(i, j));
          lineStart = false;
          i = j;
          continue;
        }
      }
    }

    // Block comments.
    let matchedBlock = false;
    for (const [open, close] of cfg.blockComments || []) {
      if (source.startsWith(open, i)) {
        let end = source.indexOf(close, i + open.length);
        end = end < 0 ? n : end + close.length;
        const text = source.slice(i, end);
        push('comment', text);
        lineStart = updateLineStart(lineStart, text);
        i = end;
        matchedBlock = true;
        break;
      }
    }
    if (matchedBlock) continue;

    // Line comments.
    let matchedLine = false;
    for (const prefix of cfg.lineComments || []) {
      if (!source.startsWith(prefix, i)) continue;
      if (prefix === '#' && cfg.hashNeedsSpace) {
        const prev = i > 0 ? source[i - 1] : '\n';
        const shebang = i === 0 && source[1] === '!';
        if (!shebang && !/[\s;({|&]/.test(prev)) continue;
      }
      let end = source.indexOf('\n', i + prefix.length);
      if (end < 0) end = n;
      const text = source.slice(i, end);
      push('comment', text);
      lineStart = false;
      i = end;
      matchedLine = true;
      break;
    }
    if (matchedLine) continue;

    // Strings (with optional Python triple quotes).
    if ((cfg.quotes || []).includes(ch)) {
      let end;
      if (cfg.tripleQuotes && source.startsWith(ch + ch + ch, i)) {
        end = scanTriple(i, ch);
      } else if (ch === '`' && cfg.multilineBacktick) {
        end = scanQuoted(i, ch);
      } else {
        end = scanQuoted(i, ch);
      }
      const text = source.slice(i, end);
      let type = 'string';
      if (cfg.stringKeys) {
        let k = end;
        while (k < n && /\s/.test(source[k])) k += 1;
        if (source[k] === ':') type = 'tag';
      }
      push(type, text);
      lineStart = updateLineStart(lineStart, text);
      if (cfg.shellCommands) cmdPos = false;
      i = end;
      continue;
    }

    // C/Rust preprocessor or attribute introducers.
    if (cfg.directives && ch === '#') {
      if (lineStart) {
        let j = i + 1;
        while (j < n && /[A-Za-z_]/.test(source[j])) j += 1;
        if (j > i + 1) {
          push('keyword', source.slice(i, j));
          lineStart = false;
          i = j;
          continue;
        }
      }
      if (source[i + 1] === '[' || (source[i + 1] === '!' && source[i + 2] === '[')) {
        let j = i + (source[i + 1] === '!' ? 3 : 2);
        let depth = 1;
        while (j < n && depth > 0) {
          if (source[j] === '[') depth += 1;
          else if (source[j] === ']') depth -= 1;
          j += 1;
        }
        push('keyword', source.slice(i, j));
        lineStart = false;
        i = j;
        continue;
      }
    }

    // Decorators in Python/Java-style code.
    if (cfg.decorators && ch === '@' && IDENT_START.test(source[i + 1] || '')) {
      let j = i + 2;
      while (j < n && /[A-Za-z0-9_.$]/.test(source[j])) j += 1;
      push('function', source.slice(i, j));
      lineStart = false;
      i = j;
      continue;
    }

    // PHP/shell variables.
    if (cfg.variables && ch === '$' && /[A-Za-z_{(@*#?$!0-9-]/.test(source[i + 1] || '')) {
      let j = i + 1;
      if (source[j] === '{') {
        const close = source.indexOf('}', j);
        j = close < 0 ? n : close + 1;
      } else {
        while (j < n && /[A-Za-z0-9_]/.test(source[j])) j += 1;
        if (j === i + 1) j += 1;
      }
      push('variable', source.slice(i, j));
      lineStart = false;
      if (cfg.shellCommands) cmdPos = false;
      i = j;
      continue;
    }

    // Shell command flags such as -la / --color.
    if (cfg.flags && ch === '-' && /[A-Za-z-]/.test(source[i + 1] || '') && !cmdPos) {
      let j = i + 2;
      while (j < n && /[A-Za-z0-9_-]/.test(source[j])) j += 1;
      push('variable', source.slice(i, j));
      lineStart = false;
      i = j;
      continue;
    }

    // Numbers.
    if (DIGIT.test(ch) || (ch === '.' && DIGIT.test(source[i + 1] || ''))) {
      const end = scanNumber(i);
      push('number', source.slice(i, end));
      lineStart = false;
      i = end;
      continue;
    }

    // Identifiers / keywords / calls.
    if (IDENT_START.test(ch)) {
      let j = i + 1;
      while (j < n && IDENT_PART.test(source[j])) j += 1;
      const word = source.slice(i, j);
      const lower = word.toLowerCase();
      let k = j;
      while (k < n && /[ \t]/.test(source[k])) k += 1;
      const callNext = source[k] === '(';
      const macroNext = cfg.macros && source[k] === '!' && /[A-Za-z_(\[{]/.test(source[k + 1] || '');
      let type = null;
      if (LITERALS.has(lower)) type = 'number';
      else if (cfg.keywords.has(cfg.caseInsensitive ? lower : word)) type = 'keyword';
      else if (callNext || macroNext) type = 'function';
      else if (cfg.shellCommands && cmdPos) type = 'function';

      if (type) push(type, word);
      else emit(word);
      lineStart = false;
      if (cfg.shellCommands) {
        if (type === 'keyword') cmdPos = /^(?:if|then|else|elif|do|while|until|time|!)$/.test(word);
        else if (/^(?:sudo|env|nohup|command)$/.test(word)) cmdPos = true;
        else cmdPos = false;
      }
      i = j;
      continue;
    }

    // Shell command separators restore command position.
    if (cfg.shellCommands && /[;|&(){}]/.test(ch)) {
      emit(ch);
      cmdPos = true;
      lineStart = false;
      i += 1;
      continue;
    }

    if (cfg.shellCommands && ch === '\n') {
      emit(ch);
      cmdPos = true;
      lineStart = true;
      i += 1;
      continue;
    }

    emit(ch);
    lineStart = ch === '\n';
    i += 1;
  }
  flush();
  return tokens;
}

function tokenizeMarkup(source) {
  const tokens = [];
  let plain = '';
  let i = 0;
  const n = source.length;
  let lineStart = true;
  const flush = () => {
    if (plain) {
      tokens.push({ text: plain });
      plain = '';
    }
  };
  const push = (type, text) => {
    if (!text) return;
    flush();
    tokens.push({ type, text });
  };
  const emit = (text) => {
    if (text) {
      plain += text;
      lineStart = updateLineStart(lineStart, text);
    }
  };

  while (i < n) {
    if (source.startsWith('<!--', i)) {
      let end = source.indexOf('-->', i + 4);
      end = end < 0 ? n : end + 3;
      const text = source.slice(i, end);
      push('comment', text);
      lineStart = updateLineStart(lineStart, text);
      i = end;
      continue;
    }
    if (source[i] === '<' && /[A-Za-z!/?]/.test(source[i + 1] || '')) {
      let j = i + 1;
      if (source[j] === '!') {
        let end = source.indexOf('>', j);
        end = end < 0 ? n : end + 1;
        const text = source.slice(i, end);
        push('keyword', text);
        lineStart = updateLineStart(lineStart, text);
        i = end;
        continue;
      }
      if (source[j] === '?') {
        let end = source.indexOf('?>', j);
        end = end < 0 ? n : end + 2;
        const text = source.slice(i, end);
        push('keyword', text);
        lineStart = updateLineStart(lineStart, text);
        i = end;
        continue;
      }
      const closing = source[j] === '/';
      if (closing) j += 1;
      emit(closing ? '</' : '<');
      if (/[A-Za-z]/.test(source[j] || '')) {
        const start = j;
        while (j < n && /[A-Za-z0-9_:.-]/.test(source[j])) j += 1;
        push('tag', source.slice(start, j));
      }
      // Attributes until the closing >.
      let expectValue = false;
      while (j < n) {
        if (source[j] === '>') {
          emit('>');
          j += 1;
          break;
        }
        if (source[j] === '/' && source[j + 1] === '>') {
          emit('/>');
          j += 2;
          break;
        }
        if (/\s/.test(source[j])) {
          let k = j + 1;
          while (k < n && /\s/.test(source[k])) k += 1;
          emit(source.slice(j, k));
          j = k;
          continue;
        }
        if (source[j] === '=') {
          emit('=');
          expectValue = true;
          j += 1;
          continue;
        }
        if (source[j] === '"' || source[j] === "'") {
          const quote = source[j];
          let k = j + 1;
          while (k < n && source[k] !== quote) k += 1;
          const end = k < n ? k + 1 : n;
          push('string', source.slice(j, end));
          expectValue = false;
          j = end;
          continue;
        }
        if (source[j] === '<') break;
        // Attribute name or unquoted value.
        const start = j;
        while (j < n && !/[\s=<>]/.test(source[j])) j += 1;
        if (j === start) {
          emit(source[j]);
          j += 1;
          continue;
        }
        const attr = source.slice(start, j);
        push(expectValue ? 'string' : 'variable', attr);
        expectValue = false;
      }
      i = j;
      continue;
    }
    const next = source.indexOf('<', i + 1);
    const end = next < 0 ? n : next;
    emit(source.slice(i, end));
    i = end;
    lineStart = /^[^\S\n]*$/.test(source.slice(source.lastIndexOf('\n', i - 1) + 1, i));
  }
  flush();
  return tokens;
}

function tokenizeCss(source) {
  const tokens = [];
  let plain = '';
  let i = 0;
  const n = source.length;
  let lineStart = true;
  let inBlock = false;
  let declStart = false;
  const flush = () => {
    if (plain) {
      tokens.push({ text: plain });
      plain = '';
    }
  };
  const push = (type, text) => {
    if (!text) return;
    flush();
    tokens.push({ type, text });
  };
  const emit = (text) => {
    if (text) {
      plain += text;
      lineStart = updateLineStart(lineStart, text);
    }
  };
  const scanString = (start, quote) => {
    let j = start + 1;
    while (j < n) {
      if (source[j] === '\\') {
        j += 2;
        continue;
      }
      if (source[j] === quote) return j + 1;
      if (source[j] === '\n' && quote !== '"' && quote !== "'") return j;
      j += 1;
    }
    return n;
  };

  while (i < n) {
    const ch = source[i];
    if (/\s/.test(ch)) {
      let j = i + 1;
      while (j < n && /\s/.test(source[j])) j += 1;
      emit(source.slice(i, j));
      i = j;
      continue;
    }
    if (source.startsWith('/*', i)) {
      let end = source.indexOf('*/', i + 2);
      end = end < 0 ? n : end + 2;
      const text = source.slice(i, end);
      push('comment', text);
      lineStart = updateLineStart(lineStart, text);
      i = end;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const end = scanString(i, ch);
      const text = source.slice(i, end);
      push('string', text);
      lineStart = updateLineStart(lineStart, text);
      i = end;
      continue;
    }
    if (ch === '{') {
      emit(ch);
      inBlock = true;
      declStart = true;
      lineStart = false;
      i += 1;
      continue;
    }
    if (ch === '}') {
      emit(ch);
      inBlock = false;
      declStart = false;
      lineStart = false;
      i += 1;
      continue;
    }
    if (ch === ';') {
      emit(ch);
      if (inBlock) declStart = true;
      lineStart = false;
      i += 1;
      continue;
    }
    if (ch === ':') {
      if (inBlock) declStart = false;
      emit(ch);
      lineStart = false;
      i += 1;
      continue;
    }
    if (ch === '@' && /[A-Za-z-]/.test(source[i + 1] || '')) {
      let j = i + 1;
      while (j < n && /[A-Za-z0-9-]/.test(source[j])) j += 1;
      push('keyword', source.slice(i, j));
      lineStart = false;
      i = j;
      continue;
    }
    if (ch === '!' && source.startsWith('!important', i)) {
      push('keyword', '!important');
      lineStart = false;
      i += '!important'.length;
      continue;
    }
    if (inBlock && ch === '#' && /^#[0-9a-fA-F]{3,8}\b/.test(source.slice(i, i + 10))) {
      const match = /^#[0-9a-fA-F]{3,8}\b/.exec(source.slice(i, i + 10));
      push('number', match[0]);
      lineStart = false;
      i += match[0].length;
      continue;
    }
    if (DIGIT.test(ch) || (ch === '.' && DIGIT.test(source[i + 1] || ''))) {
      let j = i + 1;
      while (j < n && /[0-9.]/.test(source[j])) j += 1;
      if (source[j] === '%') j += 1;
      while (j < n && /[A-Za-z%]/.test(source[j])) j += 1;
      push('number', source.slice(i, j));
      lineStart = false;
      i = j;
      continue;
    }
    if (/[A-Za-z_-]/.test(ch)) {
      let j = i + 1;
      while (j < n && /[A-Za-z0-9_-]/.test(source[j])) j += 1;
      const word = source.slice(i, j);
      let k = j;
      while (k < n && /[ \t]/.test(source[k])) k += 1;
      if (!inBlock) {
        push('tag', word);
      } else if (declStart && source[k] === ':') {
        push('variable', word);
      } else if (source[k] === '(') {
        push('function', word);
      } else if (CSS_VALUE_KEYWORDS.has(word) || word.startsWith('--')) {
        push('keyword', word);
      } else {
        emit(word);
      }
      lineStart = false;
      i = j;
      continue;
    }
    emit(ch);
    lineStart = ch === '\n';
    i += 1;
  }
  flush();
  return tokens;
}

/** Parse source into `{ type?, text }` tokens without touching the DOM. */
export function tokenizeCode(source, lang) {
  if (!source) return [];
  if (lang === 'markup') return tokenizeMarkup(source);
  if (lang === 'css') return tokenizeCss(source);
  return tokenizeGeneric(source, lang);
}

/** Language detection from EPUB classes (`language-rust`, `sourceCode python`, …). */
export function detectLanguage(pre, code, source) {
  return (
    languageFromElement(code) ||
    languageFromElement(pre) ||
    inferLanguage(source)
  );
}

/** Apply GitHub-like token markup to every `<pre>` block inside `root`. */
export function highlightCodeBlocks(root) {
  if (!root || !root.querySelectorAll) return;
  const blocks = root.querySelectorAll('pre');
  let total = 0;
  let processed = 0;
  for (const pre of blocks) {
    if (processed >= MAX_BLOCKS || total >= MAX_TOTAL_CHARS) break;
    const source = pre.textContent || '';
    if (!source.trim()) continue;
    const codeEl = pre.querySelector('code');
    const lang = detectLanguage(pre, codeEl, source);
    pre.classList.add('ul-code-block');
    pre.setAttribute('data-ul-lang', lang);
    processed += 1;
    if (source.length > MAX_BLOCK_CHARS || total + source.length > MAX_TOTAL_CHARS) {
      continue;
    }
    total += source.length;
    const tokens = tokenizeCode(source, lang);
    const doc = pre.ownerDocument;
    const frag = doc.createDocumentFragment();
    for (const token of tokens) {
      if (!token.type) {
        frag.appendChild(doc.createTextNode(token.text));
      } else {
        const span = doc.createElement('span');
        span.className = `ul-tok-${token.type}`;
        span.textContent = token.text;
        frag.appendChild(span);
      }
    }
    const code = doc.createElement('code');
    code.className = 'ul-code';
    code.appendChild(frag);
    pre.replaceChildren(code);
  }
}
