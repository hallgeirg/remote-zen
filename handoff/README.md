# Oppdragsvisning

Åpne et konkret resultat fra et oppdrag på telefonen. Se én versjon eller sammenlign to ved samme steg. Prøv en interaktiv variant, marker et punkt og kopier et svar med en lenke til steget. En markering følger lenken til riktig bilde selv om du blar videre før du kopierer. Kommentaren holdes utenfor lenken. Svaret sendes først når du limer det inn og sender det i oppdraget.

Dette er et separat verktøy for forhåndsvisning. Det krever ingen endring i Remote Zen på telefonen, tilkobling til et skrivebord eller ny tilgang til maskiner. Eksemplet modellerer hva som skjer hvis skjermdeling blir tilgjengelig etter at en maskin er lagret med bare terminal. Det kjører med testdata. Det tester ikke de installerte appene.

## Før du starter

- Kjør fra roten av denne Git-kopien med Node 24 eller nyere. Visning og publisering bruker bare standardbiblioteket.
- For opptak på Linux trengs Python 3, PyGObject, Pycairo, GTK 3 med `broadwayd` og WebKitGTK 4.1. Arbeideren bruker en midlertidig Unix-sokkel og en egen WebKit-økt. Bruk en privat midlertidig mappe og maskinens ordinære byggekø.
- Bruk bare gjennomgåtte, selvstendige HTML-sider med syntetiske data, eller et kontrollert PNG-bilde. Alle med nettverkstilgang til forhåndsvisningen og lenken kan se materialet. Ikke bruk kundedata, passord, personlige skrivebord eller sider som trenger innlogging. En sjekksum knytter resultatet til innholdet. Den beviser ikke hvem som laget det.
- Hold resultatlager, oppdrags-ID-er og kvitteringer utenfor Git. Del kode via Git. Bare de avgrensede resultatfilene fra opptaket skal tilbake fra arbeiderne.

## Gjenta forsøket

Velg et eksisterende oppdrag. Bruk samme oppdrags-ID og samme nye kjørings-ID på begge arbeiderne. Begge er 32 små heksadesimale tegn. Lag kjørings-ID én gang med `node -p "crypto.randomUUID().replaceAll('-', '')"`.

Kjør følgende i hver sin isolerte, rene utsjekk på de to arbeiderne, med `SLOT=A` på den ene og `SLOT=B` på den andre. Sett `OUT` til en ny privat fil på hver maskin.

```sh
node handoff/capture.mjs --mission "$MISSION" --run "$RUN" --slot "$SLOT" \
  --page handoff/example/device.html --scenario handoff/example/journey.json \
  --out "$OUT"
```

Hver arbeider leser bare sporede filer på gjeldende commit i oppgitt repository (`--repo`, som standard gjeldende mappe). Kontroller maskin, commit og vellykket køkvittering før du henter hver resultatfil. HTML-en hentes på utgivermaskinen fra samme Git-commit. Endringer på disken blir ikke med.

Tilpass [testløpet](example/journey.json) og [eksempelsiden](example/device.html) for andre oppdrag. Bruk ett til fem synlige stopp. Første stopp har `expect`. Senere stopp har `click` og `expect`. Begge er enkle ID-selektorer. Klikk må endre visningen synkront. `__RZ_DATA__` og `__RZ_SLOT__` blir erstattet med JSON-verdier. Du kan også bruke forskjellige sider eller commits med identisk testløp. Bildene tas i dobbel oppløsning.

## Gi oppdraget en lenke

Bruk en eksisterende HTTPS-forhåndsvisning på det private nettet. Sett `ORIGIN` til den tildelte adressen uten avsluttende skråstrek, for eksempel `https://preview.example.ts.net:4212`. Sett `STORE` til en absolutt, privat mappe (0700). Forhåndsvisningstjenesten kjører denne kommandoen på verten og videresender den tildelte porten til samme port på 127.0.0.1.

```sh
node handoff/serve.mjs --origin "$ORIGIN" --store "$STORE" --commander
```

Ta bare med `--commander` hvis oppdraget kan åpnes på samme vert via HTTPS på port 8443. Rotadressen viser ingen oversikt. Bruk lenken fra utgiveren.

Lag en lokal spesifikasjon med de faktiske verdiene. `expires` er Unix-tid i sekunder og kan ligge inntil sju døgn frem i tid. Hent vertsnavn og full commit fra kontrollerte kjøringer. Stiene er relative til mappen du kjører fra, eller absolutte. Sett `repo` per variant hvis kildene ligger i en annen lokal Git-kopi.

```json
{
  "mission": "11111111111111111111111111111111",
  "run": "22222222222222222222222222222222",
  "title": "Når dukker skjermdeling opp?",
  "question": "Hva bør skje når maskinen går av nettet?",
  "expires": 1800000000,
  "criteria": ["A1", "A2"],
  "scenario": "handoff/example/journey.json",
  "variants": [
    {
      "label": "Bruk lagret liste", "host": "worker-a",
      "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "page": "handoff/example/device.html", "capture": "/private/A.json", "interactive": true
    },
    {
      "label": "Sjekk på nytt", "host": "worker-b",
      "revision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
      "page": "handoff/example/device.html", "capture": "/private/B.json", "interactive": true
    }
  ]
}
```

```sh
node handoff/publish.mjs --origin "$ORIGIN" --store "$STORE" --spec "$SPEC"
```

- Utgiveren returnerer `url` og `result_view`. Med `--report` får du i stedet JSON til en delrapport i eksisterende `commander-mission report`. Kontroller innholdet, kriteriene og oppdraget før innsending. Kommandoen sender ingenting selv.
- For ett opptak, behold bare A. For et manuelt skjermbilde, bruk én variant med `label`, `host`, oppgitt `revision` og `image` (PNG, maks 2 MiB). Utelat `capture`, `scenario` og `interactive`. Bildet får en tydelig merknad om oppgitt kilde.
- `interactive` er av som standard. Når det er slått på, åpnes den gjennomgåtte siden i en isolert ramme og de lagrede klikkene frem til valgt steg gjentas. Skjermbildet dokumenterer resultatet på arbeideren. En interaktiv side kan se litt annerledes ut på telefonen.
- Utgiveren sammenholder oppdrag, kjøring, plass, maskin, commit, kilde, testdata, antall steg, bildemål og sjekksummer. To varianter åpner på første ulike PNG. Dette er en sammenligning av bildefiler, uten automatisk kvalitetsvurdering.

## Bytte, stoppe og teste

Samme publisering kan gjentas med samme inngang. For å bytte ut et resultat, bruk en ny kjørings-ID, nye opptak og `--replace` med hele gjeldende `result_view.digest`. Gamle lenker får HTTP 410. Utløp kontrolleres ved hver forespørsel. En visning som allerede er åpen kontrolleres også når brukeren vender tilbake, åpner et forsøk eller kopierer et svar. Allerede nedlastede bilder kan ikke kalles tilbake.

For å trekke tilbake én visning, fjern dens `<mission>.json` fra det private lageret. Utløp stenger lesetilgangen, men sletter ikke filen. Hvis en avbrutt publisering etterlater `.json.lock`, kontroller først at ingen utgiver kjører, og fjern kun den aktuelle låsefilen. Ved avslutning kan verten stoppe akkurat denne forhåndsvisningen og rydde testfilene.

Kjør `node --test --test-concurrency=1 handoff/test/*.test.mjs` i byggekøen. Testene bruker midlertidige Git-kopier, en isolert lokal HTTP-tjener, fiktive data og WebKit. De sjekker også avvisning av gamle lenker og feil grunnlag, mobilbredder, valgte steg, merknader og gjenåpning etter nettbrudd.
