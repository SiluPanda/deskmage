"""Forms and the texts they are filled in from, written by hand. A field: (label, hint, kind, options, right answer).
kinds: text, number, date (YYYY-MM-DD), one (of the options), many (of them). "-" means that the text does not say."""
OWN = [
 dict(name="workshop", text="""From: Lena Hoffmann <lena.hoffmann@quarrytools.example>
Subject: Workshop in March
Hi Tom,
please sign me up for the soldering workshop on 14 March 2027. I am bringing my colleague Paul, so we are two people.
I eat everything, Paul is vegetarian.
You can reach me at +49 30 5550 188 until six.
Our company is Quarry Tools GmbH in Berlin.
Best, Lena""", fields=[
  ("Your name", "", "text", None, "Lena Hoffmann"), ("Email", "", "text", None, "lena.hoffmann@quarrytools.example"),
  ("Phone", "", "text", None, "+49 30 5550 188"), ("Company", "", "text", None, "Quarry Tools GmbH"),
  ("Workshop", "", "one", ["Woodturning", "Soldering", "Laser cutting"], "Soldering"), ("Date", "", "date", None, "2027-03-14"),
  ("Number of people", "", "number", None, "2"), ("Vegetarian meals", "How many", "number", None, "1"),
  ("Discount code", "", "text", None, "-")]),
 dict(name="address change", text="""Dear Sir or Madam,
I am writing to tell you that we are moving. From 1 May 2027 our new address is 27 Orchard Lane, Bristol BS4 2QW.
Until then we live at 8 Mill Street, Bath BA1 3JN.
My customer number is 40-7718. My phone number stays the same, 0117 555 0163.
Yours faithfully,
Daniel Okafor""", fields=[
  ("First name", "", "text", None, "Daniel"), ("Last name", "", "text", None, "Okafor"), ("Customer number", "", "text", None, "40-7718"),
  ("New street and house number", "", "text", None, "27 Orchard Lane"), ("New town", "", "text", None, "Bristol"), ("New postcode", "", "text", None, "BS4 2QW"),
  ("Valid from", "", "date", None, "2027-05-01"), ("Email", "", "text", None, "-"), ("Old postcode", "", "text", None, "BA1 3JN")]),
 dict(name="expense", text="""CAFE LINDEN
Marktplatz 4, 79098 Freiburg
Receipt no. 20391   12.11.2026  13:07
2 x Soup of the day     13.80
1 x Mineral water        3.20
1 x Espresso             2.60
Total EUR               19.60
incl. 7% VAT             0.97
incl. 19% VAT            0.93
Paid by card
Thank you for your visit""", fields=[
  ("Merchant", "", "text", None, "CAFE LINDEN"), ("Date of purchase", "", "date", None, "2026-11-12"), ("Amount", "", "number", None, "19.60"),
  ("Currency", "", "one", ["EUR", "USD", "GBP", "CHF"], "EUR"), ("Category", "", "one", ["Travel", "Hotel", "Meals", "Office supplies"], "Meals"),
  ("Payment", "", "one", ["Cash", "Card", "Bank transfer"], "Card"), ("Receipt number", "", "text", None, "20391"), ("Project code", "", "text", None, "-"),
  ("VAT in total", "", "number", None, "1.90")]),
 dict(name="doctor", text="""Notes for the call to the clinic
- it is for my daughter Nora, born 9 August 2019
- I am Ingrid Solberg, mobile 555-0177
- rash on both arms since Friday, no fever
- allergic to penicillin
- best on weekday mornings, not on Wednesday
- insured with Fjord Health, number FH 220 918 4""", fields=[
  ("Patient's name", "", "text", None, "Nora"), ("Patient's date of birth", "", "date", None, "2019-08-09"), ("Parent or guardian", "", "text", None, "Ingrid Solberg"),
  ("Phone", "", "text", None, "555-0177"), ("Reason for the visit", "", "text", None, ("rash",)), ("Fever", "", "one", ["Yes", "No"], "No"),
  ("Allergies", "", "text", None, ("penicillin",)), ("Preferred time", "", "one", ["Morning", "Afternoon", "Evening"], "Morning"), ("Insurance number", "", "text", None, "FH 220 918 4"),
  ("Family doctor", "", "text", None, "-")]),
 dict(name="parcel", text="""Order 88-2041 from 3 December 2026
Ship to: Amara Diallo, 114 Cedar Avenue, Apt 5, Portland, OR 97214
Bill to: Moussa Diallo, 9 Harbor View, Seattle, WA 98101
2 x ceramic bowl, blue (0.6 kg each)
1 x teapot (1.1 kg)
Gift wrap: yes. Card text: Happy birthday, Amara!
Delivery: standard""", fields=[
  ("Recipient", "", "text", None, "Amara Diallo"), ("Street", "", "text", None, ("114 Cedar Avenue",)), ("City", "", "text", None, "Portland"), ("State", "", "one", ["CA", "OR", "WA", "NV"], "OR"),
  ("ZIP code", "", "text", None, "97214"), ("Weight in kg", "Of the whole parcel", "number", None, "2.3"), ("Number of items", "", "number", None, "3"),
  ("Service", "", "one", ["Standard", "Express", "Same day"], "Standard"), ("Gift wrap", "", "one", ["Yes", "No"], "Yes"), ("Phone of the recipient", "", "text", None, "-")]),
 dict(name="talk", text="""Hello program committee,
I'd like to give a talk at your conference. Its title is "Bees on the balcony: what a year of data taught me".
It takes 25 minutes and needs no knowledge of programming. I have given it once before, at the Hobby Science Day in Utrecht in 2025.
I'll need a projector and sound.
My name is Joost van Dijk, I work as a gardener at the city of Utrecht, and I tweet as @balconybees.
joost@balconybees.example""", fields=[
  ("Speaker", "", "text", None, "Joost van Dijk"), ("Email", "", "text", None, "joost@balconybees.example"), ("Job", "", "text", None, ("gardener",)), ("Employer", "", "text", None, ("city of Utrecht",)),
  ("Title of the talk", "", "text", None, "Bees on the balcony: what a year of data taught me"), ("Length in minutes", "", "one", ["15", "25", "45"], "25"), ("Level", "", "one", ["Beginner", "Intermediate", "Expert"], "Beginner"),
  ("Equipment", "Tick what you need.", "many", ["Projector", "Sound", "Whiteboard", "Microphone"], "Projector, Sound"), ("Given before?", "", "one", ["Yes", "No"], "Yes"), ("Travel costs", "", "text", None, "-")]),
 dict(name="claim", text="""Hi, this is Carla Mendes. On Tuesday, 6 October 2026, at about half past five in the afternoon, I hit a post in the car park of the Riverside Mall in Dayton.
Nobody was hurt. The front bumper and the left headlight are broken. The car still drives.
It is my grey Toyota Corolla from 2021, plate HKT 4402. Policy number 7731-009-52.
The garage says about 1,240 dollars. Call me at 555-0119 please.""", fields=[
  ("Policy holder", "", "text", None, "Carla Mendes"), ("Policy number", "", "text", None, "7731-009-52"), ("Date of the accident", "", "date", None, "2026-10-06"), ("Place", "", "text", None, ("Riverside Mall",)),
  ("Make and model", "", "text", None, "Toyota Corolla"), ("Year of the car", "", "number", None, "2021"), ("License plate", "", "text", None, "HKT 4402"), ("Was anybody hurt?", "", "one", ["Yes", "No"], "No"),
  ("Damaged parts", "", "many", ["Front bumper", "Rear bumper", "Headlight", "Windshield", "Door"], "Front bumper, Headlight"), ("Estimated cost in dollars", "", "number", None, "1240"), ("Police report number", "", "text", None, "-")]),
 dict(name="rental", text="""About us
Kofi (34, nurse at St. Mary's Hospital, 3,900 a month after tax) and Abena (32, freelance translator, about 2,400 a month after tax), one child, no pets, both non-smokers.
We'd like to move in on 1 February 2027 and stay for at least three years.
Our landlord now: Mr. Petersen, 555-0125, will gladly tell you about us.
Kofi Mensah, kofi.mensah@example.invalid, 555-0180""", fields=[
  ("Main applicant", "", "text", None, "Kofi Mensah"), ("Occupation of the main applicant", "", "text", None, ("nurse",)), ("Employer of the main applicant", "", "text", None, "St. Mary's Hospital"), ("Household income per month", "After tax, all together", "number", None, "6300"),
  ("Number of people", "Adults and children", "number", None, "3"), ("Pets", "", "one", ["Yes", "No"], "No"), ("Smokers", "", "one", ["Yes", "No"], "No"), ("Move-in date", "", "date", None, "2027-02-01"),
  ("Phone of your present landlord", "", "text", None, "555-0125"), ("Your phone", "", "text", None, "555-0180"), ("Bank", "", "text", None, "-")]),
 dict(name="cv plain", text="""AISHA RAHMAN
Leeds, UK | aisha.rahman@example.invalid | 07700 900461
Profile: warehouse supervisor with a forklift licence.
Experience
2021 - now: Shift supervisor, Pennine Storage
2016 - 2021: Warehouse operative, Kirkgate Foods
2015 - 2016: Shop assistant, Corner Market
Education
2015: A levels, Roundhay Sixth Form
Languages: English, Bengali, some Polish
Notice period: 4 weeks""", fields=[
  ("Full name", "", "text", None, ("AISHA RAHMAN",)), ("Town", "", "text", None, "Leeds"), ("Mobile", "", "text", None, "07700 900461"), ("Present job", "", "text", None, "Shift supervisor"), ("Present employer", "", "text", None, "Pennine Storage"),
  ("With this employer since", "Year", "number", None, "2021"), ("Previous employer", "", "text", None, "Kirkgate Foods"), ("Forklift licence", "", "one", ["Yes", "No"], "Yes"), ("Languages", "", "many", ["Bengali", "English", "French", "Polish", "Urdu"], "Bengali, English, Polish"),
  ("Notice period in weeks", "", "number", None, "4"), ("Expected salary", "", "text", None, "-")]),
 dict(name="pet", text="""Vet practice Dr. Elif Kaya, Izmir
Vaccination record
Animal: cat, female, neutered, "Mavi", European shorthair, grey
Born: April 2022   Weight: 4.1 kg
Chip: 792 0981 0034 5567
Rabies: given 18 June 2026, valid until 17 June 2029
Owner: Deniz Aydin, 555 0136""", fields=[
  ("Name of the animal", "", "text", None, "Mavi"), ("Kind of animal", "", "one", ["Dog", "Cat", "Rabbit", "Bird"], "Cat"), ("Sex", "", "one", ["Female", "Male"], "Female"), ("Chip number", "", "text", None, "792 0981 0034 5567"), ("Weight in kg", "", "number", None, "4.1"),
  ("Rabies vaccination valid until", "", "date", None, "2029-06-17"), ("Owner", "", "text", None, "Deniz Aydin"), ("Owner's phone", "", "text", None, "555 0136"), ("Vet", "", "text", None, ("Elif Kaya",)), ("Passport number", "", "text", None, "-")]),
 dict(name="bug", text="""[09:14] sam: the export button does nothing for me
[09:15] ruth: which version?
[09:16] sam: 4.2.1, on windows 11, in firefox
[09:16] sam: since yesterday's update. csv works, pdf doesn't
[09:18] ruth: anything in the console?
[09:19] sam: "TypeError: page is undefined"
[09:20] ruth: ok, three other customers have it too. I'll file it as urgent""", fields=[
  ("Reported by", "", "text", None, "sam"), ("Version", "", "text", None, "4.2.1"), ("System", "", "one", ["Windows", "macOS", "Linux"], "Windows"), ("Browser", "", "one", ["Chrome", "Edge", "Firefox", "Safari"], "Firefox"),
  ("Broken export formats", "", "many", ["CSV", "PDF", "XLSX"], "PDF"), ("Error message", "", "text", None, ("TypeError: page is undefined",)), ("Priority", "", "one", ["Low", "Normal", "Urgent"], "Urgent"), ("Customers affected", "All of them, with the first", "number", None, "4"),
  ("Ticket of the update", "", "text", None, "-")]),
 dict(name="hotel", text="""Booking confirmation 5TQ-880
Hotel Seeblick, Lucerne
Guest: Mr. Rafael Ortiz and Ms. Camila Ortiz
Arrival: Friday, 23 April 2027, after 3 pm
Departure: Monday, 26 April 2027, before 11 am
Room: double room with lake view, breakfast included
Price: CHF 210 per night
Please bring your confirmation number with you.""", fields=[
  ("Confirmation number", "", "text", None, "5TQ-880"), ("Hotel", "", "text", None, "Hotel Seeblick"), ("Town", "", "text", None, "Lucerne"), ("Arrival", "", "date", None, "2027-04-23"), ("Departure", "", "date", None, "2027-04-26"),
  ("Number of nights", "", "number", None, "3"), ("Number of guests", "", "number", None, "2"), ("Total price in CHF", "", "number", None, "630"), ("Breakfast", "", "one", ["Yes", "No"], "Yes"), ("Parking space number", "", "text", None, "-")]),
]
