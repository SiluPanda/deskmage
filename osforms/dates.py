"""dates.py PORT: how best to ask the small model for a date in a form. Only the date fields count here; the other fields are asked with them, as in a real form."""
import json, re, sys, time, urllib.request
sys.path.insert(0, "/content/kit"); from own import OWN
P = int(sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1].isdigit() else 0; D = lambda l, w, h="": (l, h, "date", None, w); T = lambda l, w, h="": (l, h, "text", None, w)
MORE = [
 dict(name="cv shop", text="Lantern Books\nNora Lindqvist\nPortland · nora.lindqvist@example.com · 555-0148\nWork\nShop Manager\nHarbor Street Books\nJanuary 2021 to present\nFull-time\nBookseller\nThe Paper Fox\nJanuary 2019 to January 2021\nPart-time\nEducation\nBachelor's degree in Literature, 2013\nWestbrook College\nLanguages\nEnglish, Swedish, Spanish\nOther details\nCan work on weekends: Yes\nCan start on: 1 March 2027", fields=[T("First name", "Nora"), T("Last name", "Lindqvist"), T("Email", ""), T("Phone", ""), T("City", ""), T("Current job title", "Shop Manager"), T("Current employer", ""), ("Year you started there", "", "text", None, "2021"), ("Highest level of education", "", "one", ["Choose one", "High school", "Bachelor's degree", "Master's degree", "Doctorate"], ""), T("Where you earned it", "Westbrook College"), D("Earliest start date", "2027-03-01"), ("Languages you speak", "", "many", ["English", "French", "Spanish", "Swedish"], ""), ("Can you work on weekends?", "", "one", ["Yes", "No"], "Yes"), T("Referral code", "-")]),
 dict(name="hotel", text="Hotel Marlow\n18 Quay Road, Dunmore\nInvoice no. HM-7731, printed on 15 November 2026\nGuest: Priya Raman\nArrival 12 November 2026, departure 14 November 2026\nTotal in euros\n293.40\nPaid in full by card.", fields=[T("VENDOR", "Hotel Marlow"), T("INVOICE NUMBER", "HM-7731"), T("EMPLOYEE", "Priya Raman"), D("FROM", "2026-11-12"), D("TO", "2026-11-14"), T("PROJECT CODE", "-")]),
 dict(name="clinic", text="From: Omar Haddad <omar.haddad@example.org>\nHello,\nI moved to the city in October and am looking for a new doctor. I was born on 4 May 1988. For two weeks now my left knee has hurt. Mornings suit me best.\nMy insurance is with Northstar Health, and the member number is NH-20418.", fields=[T("Full name", "Omar Haddad"), D("Date of birth", "1988-05-04"), T("Member number", "NH-20418")]),
 dict(name="lease", text="Rental agreement\nLandlord: Birch & Sons\nTenant: Marta Oliveira\nSigned on 3 February 2027\nThe lease begins on 1 April 2027 and ends on 31 March 2029.\nRent: 940.00 a month, first due on 5 April 2027", fields=[T("Tenant", "Marta Oliveira"), D("Move-in date", "2027-04-01"), D("Lease ends", "2029-03-31"), D("Date signed", "2027-02-03"), D("First payment", "2027-04-05")]),
 dict(name="car", text="Service record\nCar: blue estate, plate KLM 482\nLast service\nMay 6, 2026\nNext service due\nMay 6, 2027\nFirst registered\nSeptember 21, 2019\nOwner\nTobias Brandt", fields=[T("Owner", "Tobias Brandt"), T("Licence plate", "KLM 482"), D("Date of first registration", "2019-09-21"), D("Previous service", "2026-05-06"), D("Next service", "2027-05-06")]),
 dict(name="passport", text="Traveller profile\nSurname: Nakamura\nGiven name: Yuki\nDate of birth: 1991-07-30\nPassport issued: 2022-02-11\nPassport expires: 2032-02-10", fields=[T("Family name", "Nakamura"), D("Born on", "1991-07-30"), D("Issue date", "2022-02-11"), D("Expiry date", "2032-02-10"), D("Visa valid until", "-")]),
 dict(name="invoice", text="INVOICE 5519\nPine Valley Printing\nInvoice date: 01/18/2027\nDue date: 02/17/2027\nDelivered: 01/15/2027\n500 flyers\nTotal: $310.00", fields=[T("Supplier", "Pine Valley Printing"), D("Invoice date", "2027-01-18"), D("Payment due", "2027-02-17"), D("Date of delivery", "2027-01-15")]),
 dict(name="leave", text="Hi Sam,\nI would like to take some days off. My last working day before that is Friday, 9 July 2027, and I will be away from 12 July 2027 until 30 July 2027. I am back at my desk on 2 August 2027.\nThanks,\nBeatriz", fields=[T("Employee", "Beatriz"), D("First day of leave", "2027-07-12"), D("Last day of leave", "2027-07-30"), D("Back at work on", "2027-08-02")]),
 dict(name="school", text="Enrolment\nChild: Ilse Verbeek, born 22.08.2020\nMother: Hanne Verbeek\nStarts school on 01.09.2026\nLast vaccination on 14.03.2026", fields=[T("Child's name", "Ilse Verbeek"), D("Date of birth", "2020-08-22"), D("First day of school", "2026-09-01"), D("Vaccinated on", "2026-03-14")]),
 dict(name="event", text="Community fair\nWe rent the hall from 8 May 2027 to 9 May 2027. Please send the papers by 20 April 2027. Contact: Ruth Achterberg, 555-0119", fields=[T("Contact person", "Ruth Achterberg"), D("Start", "2027-05-08"), D("End", "2027-05-09"), D("Deadline for documents", "2027-04-20")]),
 dict(name="warranty", text="Kitchen Mixer K200\nSerial number 88-41-207\nBought at Volt & Co. on October 2, 2026\nIt broke on December 11, 2026\nWarranty until October 2, 2028", fields=[T("Product", "Kitchen Mixer K200"), D("Purchase date", "2026-10-02"), D("Date of the fault", "2026-12-11"), D("Warranty ends", "2028-10-02")]),
 dict(name="flight", text="Your trip\nOut: Tuesday, 9 February 2027, 08:15, Lisbon to Oslo\nBack: Sunday, 14 February 2027, 17:40, Oslo to Lisbon\nBooked on 4 January 2027 by Rui Tavares", fields=[T("Passenger", "Rui Tavares"), D("Departure", "2027-02-09"), D("Return", "2027-02-14"), D("Date of booking", "2027-01-04")]),
 dict(name="no date", text="Hello, I am Pavel Novak from Brno. I would like to join the chess club. I have played since 2015. My mail is pavel@novak.example", fields=[T("Name", "Pavel Novak"), T("Town", "Brno"), D("Date of birth", "-"), D("Joining on", "-")]),
 dict(name="membership", text="Member: Asha Pillai\nMember since 1 June 2023\nMembership runs until 31 May 2027\nWants to cancel at the end of the period", fields=[T("Name", "Asha Pillai"), D("Joined on", "2023-06-01"), D("Cancel as of", "2027-05-31"), D("Date of birth", "-")]),
]
ALL = [dict(o) for o in OWN if any(f[2] == "date" for f in o["fields"])] + MORE
M = "January February March April May June July August September October November December".split(); MO = "|".join(M)
RX = re.compile(rf"\b(?:(?P<d1>\d{{1,2}})(?:st|nd|rd|th)?(?: of)? (?P<m1>{MO}),? (?P<y1>(?:19|20)\d\d)|(?P<m2>{MO}) (?P<d2>\d{{1,2}})(?:st|nd|rd|th)?,? (?P<y2>(?:19|20)\d\d)|(?P<y3>(?:19|20)\d\d)-(?P<m3>\d\d)-(?P<d3>\d\d)|(?P<d4>\d{{1,2}})\.(?P<m4>\d{{1,2}})\.(?P<y4>(?:19|20)\d\d)|(?P<m5>\d{{1,2}})/(?P<d5>\d{{1,2}})/(?P<y5>(?:19|20)\d\d))\b")
def iso(m):
    g = {k[0]: v for k, v in m.groupdict().items() if v}; mo = g["m"]; mo = M.index(mo) + 1 if mo in M else int(mo); return f'{g["y"]}-{mo:02d}-{int(g["d"]):02d}'
def found(text, words):
    out, lines = [], [l.strip() for l in text.split("\n")]; lines = [l for l in lines if l]
    for i, l in enumerate(lines):
        end = 0
        for m in RX.finditer(l):
            before = l[end:m.start()].strip(" ,.;·"); before = re.split(r"[.;!?] ", before)[-1]
            if not before and end == 0 and i: before = lines[i - 1]
            said = " ".join(before.split()[-words:] + [m.group()]).strip(); out.append((said, iso(m))); end = m.end()
    return out
SYS = "You fill in forms for a person. You get a text and the fields of a form. Answer every field on a line of its own: its number, a colon and the answer. Take the answers from the text alone, and copy names, numbers and addresses exactly. If the text does not say it, answer -. For a number that has to be worked out, write the sum, for example (12 - 9) + 4 * 2."
RULES = '\nline ::= [^\\n]{1,300}\nwords ::= [^\\n]{1,40}\nn ::= [0-9]{1,9} ("." [0-9]{1,2})?\nterm ::= n | "(" n " " [-+*] " " n ")"\nsum ::= term (" " [-+*] " " term){0,6} | "-"\ndate ::= [0-9]{4} "-" [0-9]{2} "-" [0-9]{2} | "-"\n'
lit = lambda s: json.dumps(s, ensure_ascii=False)
def ask(sys_, user, g):
    b = {"messages": [{"role": "system", "content": sys_}, {"role": "user", "content": user}], "temperature": 0.0, "max_tokens": 1200, "cache_prompt": True, "lora": [{"id": 0, "scale": 0.0}], "chat_template_kwargs": {"enable_thinking": False}, "grammar": g}
    r = urllib.request.Request(f"http://127.0.0.1:{P}/v1/chat/completions", json.dumps(b).encode(), {"Content-Type": "application/json"})
    return json.load(urllib.request.urlopen(r, timeout=300))["choices"][0]["message"]["content"]
def run(v, o):
    fs = o["fields"]; words = {"choice3": 3, "choice5": 5, "choice8": 8}.get(v.split("-")[0], 0); dates = found(o["text"], words) if words else []
    def told(n, f):
        l, h, k, op, _ = f; s = f"{n}. {l}" + (f" ({h})" if h else "")
        if k == "date" and dates: return s + ": which date? " + " / ".join(d for d, _ in dates)
        return s + {"text": "", "number": ": a number", "date": ": YYYY-MM-DD" if v.startswith("iso") else ": the date, as the text has it", "one": ": " + " / ".join(op or []), "many": ": any of " + ", ".join(op or [])}[k]
    def rule(f):
        k, op = f[2], f[3]
        if k == "date": return "date" if v.startswith("iso") else "(" + " | ".join([lit(d) for d, _ in dates] + ['"-"']) + ")" if dates else '"-"' if words else "words"
        if k == "one": return "(" + " | ".join([lit(x) for x in op] + ['"-"']) + ")"
        if k == "many": a = "(" + " | ".join(lit(x) for x in op) + ")"; return f'({a} (", " {a})* | "-")'
        return {"text": "line", "number": "sum"}[k]
    split = v.endswith("-own"); got = {}
    idx = [i for i, f in enumerate(fs) if not split or f[2] == "date"]
    for idx in [[i] for i in idx] if v.endswith("-each-own") else [idx]:
        text = ask(SYS, f"Text:\n{o['text']}\n\nFields:\n" + "\n".join(told(n + 1, fs[i]) for n, i in enumerate(idx)), "root ::= " + ' "\\n" '.join(f'"{n + 1}: " {rule(fs[i])}' for n, i in enumerate(idx)) + RULES)
        for line in text.split("\n"):
            n, _, a = line.partition(":"); got[idx[int(n) - 1]] = a.strip()
    res = []
    for i, f in enumerate(fs):
        if f[2] != "date": continue
        a = got.get(i, "-")
        if not v.startswith("iso") and a != "-": m = RX.search(a); a = iso(m) if m and (not dates or a in dict(dates)) else "-"
        res.append((o["name"], f[0], f[4], a, a == f[4]))
    return res
import concurrent.futures as cf, collections
STYLE = {"d M y": lambda y, m, d: f"{d} {M[m - 1]} {y}", "M d, y": lambda y, m, d: f"{M[m - 1]} {d}, {y}", "y-m-d": lambda y, m, d: f"{y}-{m:02d}-{d:02d}"}
def styled(o, st): return dict(o, name=f'{o["name"]} [{st}]', text=RX.sub(lambda m: STYLE[st](*map(int, iso(m).split("-"))), o["text"]))
SET = [styled(o, st) for st in STYLE for o in ALL]
SET += [dict(o, name=o["name"] + " rev", fields=o["fields"][::-1]) for o in SET]
if __name__ == "__main__":
  for v in sys.argv[2:] or ["iso", "copy", "copy-own", "iso-own", "copy-each-own", "iso-each-own"]:
      t = time.time()
      with cf.ThreadPoolExecutor(8) as ex: r = [x for rs in ex.map(lambda o: run(v, o), SET) for x in rs]
      bad = [x for x in r if not x[4]]; blank = sum(x[3] == "-" for x in bad); made = sum(x[3] != "-" and x[3] not in {d for o in SET if o["name"] == x[0] for _, d in found(o["text"], 0)} for x in bad)
      c = collections.Counter(re.sub(r" \[.*", "", n) + "/" + l for n, l, *_ in bad)
      print(f"END {v}: {len(r) - len(bad)} of {len(r)} right, {time.time() - t:.0f} s; wrong ones: {blank} blank, {made} not in the text, {len(bad) - blank - made} another date of it;", dict(c.most_common(9)))
