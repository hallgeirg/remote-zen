'use strict';
const $ = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const compact = matchMedia('(max-width: 660px)');
const dialog = $('dialog');
let view, step, mode, choice, marking, pin, expiry, generation = 0;
const single = () => view.variants.length === 1;
const currentStep = () => view.variants[0].steps[step];
const path = variant => variant.slot + '/' + step + '.png';
const selected = (button, active) => button.setAttribute('aria-pressed', String(active));

function unavailable(message) {
  generation++;
  clearTimeout(expiry);
  if (dialog.open) dialog.close();
  $('#review').hidden = true;
  $('#notice').hidden = false;
  $('#message').textContent = message;
  $('#retry').hidden = false;
  $('#panels').replaceChildren();
  for (const img of all('#compare img')) img.removeAttribute('src');
  view = null;
}

async function verify() {
  const call = generation;
  try {
    const res = await fetch('meta.json', { cache: 'no-store', signal: AbortSignal.timeout(8000) });
    if (res.status === 410) throw new Error('gone');
    if (!res.ok) throw new Error();
    const meta = await res.json();
    if (call !== generation) return false;
    if (location.pathname !== `/vis/${meta.mission}/${meta.run}/${meta.digest}/` ||
        meta.expires * 1000 <= Date.now()) throw new Error('gone');
    if (!view) {
      view = meta;
      expiry = setTimeout(() => unavailable('Visningen er utløpt. Åpne siste resultat fra oppdraget.'),
        meta.expires * 1000 - Date.now());
      setup();
    }
    return true;
  } catch (error) {
    if (call === generation) unavailable(error.message === 'gone'
      ? 'Denne visningen er utløpt eller erstattet. Åpne siste resultat fra oppdraget.'
      : 'Kan ikke bekrefte versjonen. Sjekk tilkoblingen og prøv på nytt.');
    return false;
  }
}

function deepLink(point) {
  const anchor = point ? { steg: point.step + 1, vis: point.slot, x: point.x, y: point.y }
    : { steg: step + 1, vis: mode };
  return location.origin + location.pathname + '#' + new URLSearchParams(anchor);
}

function readLink(steps) {
  const hash = new URLSearchParams(location.hash.slice(1));
  const requested = Number(hash.get('steg')) - 1;
  const slot = hash.get('vis');
  step = Number.isInteger(requested) && steps[requested] ? requested : view.start;
  mode = single() ? 'A' : ['A', 'B', 'slide', 'both'].includes(slot) ? slot : 'both';
  if (compact.matches && mode === 'both') mode = 'B';
  const x = hash.get('x'), y = hash.get('y');
  const percent = value => /^(?:100|[1-9]?[0-9])$/.test(value);
  if (requested === step && view.variants.some(v => v.slot === slot) && percent(x) && percent(y)) {
    pin = { step, slot, x: Number(x), y: Number(y) };
  }
}

function setup() {
  $('#title').textContent = view.title;
  document.title = view.title + ' · Oppdragsvisning';
  $('#question').textContent = view.question;
  if (view.back) {
    $('#back').href = view.back;
    $('#back').hidden = false;
  }
  $('#expires').textContent = 'Tilgjengelig til ' + new Date(view.expires * 1000)
    .toLocaleString('nb-NO', { dateStyle: 'medium', timeStyle: 'short' });
  const steps = view.variants[0].steps;
  if (step === undefined) readLink(steps);
  $('#steps').replaceChildren();
  $('#steps').hidden = steps.length < 2;
  steps.forEach((name, index) => {
    const button = document.createElement('button');
    const n = document.createElement('span');
    n.textContent = String(index + 1).padStart(2, '0');
    button.append(n, name);
    button.onclick = () => { marking = null; step = index; render(); };
    $('#steps').append(button);
  });
  $('#choices').hidden = $('#modes').hidden = single();
  $('#panels').replaceChildren();
  $('#sources').replaceChildren();
  const source = (name, detail) => {
    const dt = document.createElement('dt'), dd = document.createElement('dd');
    dt.textContent = name;
    dd.textContent = detail;
    $('#sources').append(dt, dd);
  };
  for (const variant of view.variants) {
    const { label, slot, host, revision, viewport, interactive, scenarioHash } = variant;
    const item = $('#panel').content.firstElementChild.cloneNode(true);
    item.dataset.slot = slot;
    item.querySelector('h2').textContent = label;
    const badge = item.querySelector('.badge');
    badge.textContent = slot;
    badge.hidden = single();
    const trial = item.querySelector('.try');
    trial.hidden = !interactive;
    trial.textContent = single() ? 'Prøv selv' : 'Prøv ' + slot;
    trial.onclick = () => openOverlay(variant, true);
    item.querySelector('.zoom').onclick = () => openOverlay(variant, false);
    item.querySelector('.mark').onclick = () => {
      marking = marking === slot ? null : slot;
      render();
    };
    item.querySelector('.expand').onclick = e => {
      if (marking !== slot) return openOverlay(variant, variant.interactive);
      const rect = e.currentTarget.getBoundingClientRect();
      const pos = n => Math.round(Math.min(1, Math.max(0, n)) * 100);
      pin = { slot, step, x: e.detail ? pos((e.clientX - rect.left) / rect.width) : 50,
        y: e.detail ? pos((e.clientY - rect.top) / rect.height) : 50 };
      marking = null;
      render();
      $('#comment').focus();
    };
    $('#panels').append(item);
    source((single() ? '' : slot + ' · ') + label, host + '\n' + revision +
      (scenarioHash ? '\n' + variant.page : '\nManuelt skjermbilde · oppgitt versjon'));
    if (slot === 'A' && scenarioHash) source('Felles testløp · ' + viewport.width + ' × ' + viewport.height,
      variant.scenario + '\n' + scenarioHash);
  }
  source('Oppdrag og kjøring', view.mission + '\n' + view.run);
  source('Visning · SHA-256', view.digest);
  $('#review').hidden = false;
  $('#notice').hidden = true;
  render();
}

function frame(img, variant) {
  img.alt = variant.label + ' · ' + currentStep();
  if (img.getAttribute('src') === path(variant)) return;
  img.onerror = () => {
    if (view && img.isConnected && img.hasAttribute('src')) unavailable('Bildet kunne ikke lastes. Kontroller visningen på nytt.');
  };
  img.width = variant.viewport.width;
  img.height = variant.viewport.height;
  img.src = path(variant);
}

function render() {
  if (!view) return;
  all('#steps button').forEach((b, i) => selected(b, step === i));
  for (const b of all('#modes button')) {
    b.hidden = compact.matches && b.value === 'both';
    selected(b, mode === b.value);
  }
  $('#reading').textContent = currentStep() + ' · ' + ({ both: 'Begge versjoner', slide: 'Dra mellom A og B' }[mode] || mode);
  $('#panels').hidden = mode === 'slide';
  $('#panels').classList.toggle('single', mode !== 'both');
  $('#compare').hidden = mode !== 'slide';
  if (mode === 'slide') {
    const [a, b] = view.variants;
    $('#a-name').textContent = 'A · ' + a.label;
    $('#b-name').textContent = 'B · ' + b.label;
    frame($('#before'), a);
    frame($('#after'), b);
  }
  for (const v of view.variants) {
    const panel = $(`[data-slot="${v.slot}"]`);
    panel.hidden = mode !== 'both' && mode !== v.slot;
    if (panel.hidden) {
      panel.querySelector('.pin').hidden = true;
      continue;
    }
    const expand = panel.querySelector('.expand'), mark = panel.querySelector('.mark');
    frame(panel.querySelector('img'), v);
    const active = marking === v.slot;
    selected(mark, active);
    mark.textContent = active ? 'Avbryt markering' : 'Marker punkt';
    expand.classList.toggle('marking', active);
    expand.classList.toggle('interactive', v.interactive);
    expand.setAttribute('aria-label', (active ? 'Trykk på et punkt i ' : v.interactive ? 'Prøv ' : 'Forstørr ') + v.label);
    const dot = panel.querySelector('.pin');
    dot.hidden = pin?.slot !== v.slot || pin.step !== step;
    if (!dot.hidden) {
      dot.style.left = pin.x + '%';
      dot.style.top = pin.y + '%';
    }
  }
  $('#pin-note').hidden = !pin;
  if (pin) $('#pin-note span').textContent = pinLabel();
  $('#share-status').textContent = '';
  draft();
}
function pinLabel() {
  return `Punkt ${pin.slot} · ${view.variants[0].steps[pin.step]} · ${pin.x} % fra venstre, ${pin.y} % fra toppen`;
}

function draft() {
  for (const b of all('#choices button')) selected(b, choice === b.value);
  $('#copy').disabled = !choice && !pin && !$('#comment').value.trim();
  $('#fallback').hidden = true;
  $('#feedback').textContent = 'Lim inn svaret i oppdraget. Ingenting sendes herfra.';
}

async function openOverlay(v, trial) {
  const before = step;
  if (!await verify() || before !== step || dialog.open) return;
  const el = document.createElement(trial ? 'iframe' : 'img');
  $('#overlay-title').textContent = v.label;
  $('#overlay-info').textContent = trial ? 'Startet på «' + currentStep() + '». Lukk for å gå tilbake.'
    : currentStep() + ' · Dra i bildet for å se hele.';
  if (trial) {
    el.title = v.label;
    el.setAttribute('sandbox', 'allow-scripts');
    el.width = v.viewport.width;
    el.height = v.viewport.height;
    el.src = v.slot + '/try#step=' + step;
  } else {
    frame(el, v);
    el.removeAttribute('width');
    el.removeAttribute('height');
  }
  $('#content').replaceChildren(el);
  dialog.showModal();
  $('#content').scrollTo(0, 0);
}

async function copy(linkOnly) {
  const notice = $(linkOnly ? '#share-status' : '#feedback');
  if (!await verify()) return;
  const selectedVariant = view.variants.find(v => v.slot === choice);
  const here = pin?.step === step && (mode === 'both' || mode === pin.slot);
  const content = linkOnly ? deepLink(here ? pin : null) : [
    selectedVariant && 'Jeg velger ' + choice + ' · ' + selectedVariant.label,
    $('#comment').value.trim(), pin && pinLabel(), view.title + ' · ' + view.variants[0].steps[pin?.step ?? step],
    'Visning ' + view.digest.slice(0, 12) + ' · ' + view.variants.map(v => v.slot + ' ' + v.revision.slice(0, 12)).join(' / '),
    deepLink(pin),
  ].filter(Boolean).join('\n');
  try {
    await navigator.clipboard.writeText(content);
    notice.textContent = linkOnly ? 'Lenken er kopiert.' : 'Kopiert. Lim inn svaret i oppdraget.';
  } catch {
    const fallback = $('#fallback');
    fallback.value = content;
    fallback.hidden = false;
    fallback.focus();
    fallback.select();
    notice.textContent = 'Kopier den markerte teksten manuelt.';
  }
}

$('#retry').onclick = () => verify();
$('#close').onclick = () => dialog.close();
dialog.onclose = () => $('#content').replaceChildren();
$('#comment').oninput = draft;
$('#pin-note button').onclick = () => { pin = null; render(); };
$('#copy').onclick = () => copy(false);
$('#share').onclick = () => copy(true);
for (const b of all('#modes button')) b.onclick = () => { marking = null; mode = b.value; render(); };
for (const b of all('#choices button')) b.onclick = () => { choice = choice === b.value ? null : b.value; draft(); };
$('.layers input').oninput = e => $('.layers').style.setProperty('--split', e.target.value + '%');
compact.onchange = () => {
  if (mode === 'both' && compact.matches) mode = 'B';
  render();
};
window.addEventListener('hashchange', () => {
  // A second link to the same result can arrive without a page load.
  generation++;
  if (dialog.open) dialog.close();
  pin = marking = null;
  step = undefined;
  if (view) {
    readLink(view.variants[0].steps);
    render();
  }
  verify();
});
window.addEventListener('offline', () => unavailable('Du er frakoblet. Koble til igjen for å bekrefte versjonen.'));
window.addEventListener('online', () => verify());
window.addEventListener('pageshow', e => { if (e.persisted) verify(); });
document.addEventListener('visibilitychange', () => { if (!document.hidden) verify(); });
verify();
