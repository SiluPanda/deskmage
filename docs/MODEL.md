# Our local model

`deskmage-e2b` is a 48 MB add-on (a LoRA adapter) for Google's
[Gemma 4 E2B](https://huggingface.co/google/gemma-4-E2B-it-qat-q4_0-gguf). It teaches that
model to work a computer: it reads your request and the text outline of the screen, and
answers with the next steps.

It never sees pixels, and it never acts by itself. Deskmage carries out the steps, and its
own rules decide which ones wait for your click.

```sh
deskmage models pull      # Google's 3.35 GB file and the add-on; it asks first
deskmage task "what is 12 times 31? use the calculator"
```

## What it reads and writes

```
Task: tell Anna I'm late
OS: macOS
Today: Thursday, December 24, 2026
Apps: Finder, Safari, Mail
Did:
- open "Mail"
- press "New Message"
Screen: "Mail" "New Message"
0 window "New Message"
1 text_field "To:" focused
2 text_field "Subject:"
3 text_area "Message body"
4 button "Send"
```

```
set 1 "To:" = "Anna"
set 3 "Message body" = "I'm late"
press 4 "Send"
```

The last step is a Red one, so it waits for your click.

The model is no good at counting days. So when a calendar is in front and you say "on Friday",
"the 3rd" or "in two weeks", Deskmage adds the date, also the way the form writes it:
`Hint: Friday is January 1, 2027 (1/1/27).`

It also went round in circles: into a wrong page, back, and into the same one again. So when it is back
at a place, Deskmage tells it what it did there:
`Hint: You were here before. From here you did: press "Advanced".`

Nor does it turn pages. If a small month shows December and you say "on March 14", it presses the 14 it
sees. Deskmage turns the month to March first, and names the grey days of the months around:
`78 button "January 1"`.

And it can forget to save. If you said "and save it", and it says that it is done but has not saved,
Deskmage presses the "Save" button that it sees, or else Ctrl+S (⌘S on a Mac).

Nor does it set the time of an event in GNOME's Calendar. In training it learned that this calendar
takes none from it, and that the time goes into the title. So Deskmage finds "at 1 pm", "from 2 to
3:30 pm" or "for 30 minutes" in your request, sets that in the form, and asks the model about the rest.

## How well it works

Requests carried out to the end, on requests and screens it was not trained on:

| | Our model | Gemma 4 E2B with six solved examples |
|---|---|---|
| A simulated computer, 1,000 requests | **95%** | 5% (of 300) |
| The same, with slow loads, failed steps and pop-ups, 600 requests | **96%** | not tried |
| One step on a real macOS screen, 1,326 of them | **97%** | 44% |

The simulated computer is ours, and so are its requests: it shows what the training did, not
how well the model does on your computer. So we also asked for 30 everyday things in real
apps on a GNOME desktop (Ubuntu 24.04), with version 0.2.0. A script checked each one afterwards,
in the files, in the app's own data or in what the app showed:

**It did 25 of 30.** Done means that the file, the event or the setting is as asked, and that
Deskmage said so.

| App | Done | Not done |
|---|---|---|
| **Files** | make a new folder called Trips in Documents<br>rename Groceries.txt in Documents to Shopping.txt<br>open the file Trip ideas in my Documents folder<br>move report.pdf from Downloads to Documents<br>copy Groceries.txt from Documents to the Desktop folder<br>show me my Downloads folder<br>make a folder called Receipts in Documents and move invoice-042.pdf from Downloads into it<br>put Old notes.txt from Documents in the trash | |
| **Text Editor** | open Text Editor and write Buy milk and eggs<br>add butter to the end of Groceries.txt in Documents and save it<br>write a note that says Call the plumber on Monday and save it as plumber.txt in Documents<br>what does my Groceries file in Documents say?<br>turn on line numbers in Text Editor | in Trip ideas.txt in Documents, change Oslo to Bergen and save it |
| **Calculator** | work out 12 times 31 with the calculator<br>what is 15% of 240? use the calculator<br>put the calculator in programming mode | switch the calculator to scientific mode |
| **Calendar** | show my calendar for the whole month<br>what is in my calendar tomorrow? | add an event called Dentist tomorrow at 10 am to my calendar<br>put Lunch with Sam in my calendar on Friday at 1 pm |
| **Contacts** | add Anna Silva to my contacts, her number is 555 0142<br>what is Ben Okafor's phone number?<br>delete Maria Lopez from my contacts | |
| **To-dos, clock** | add buy stamps to my to-do list<br>set an alarm for 7:30 in the morning<br>start a 5 minute timer | mark water the plants as done in my to-do list |
| **No such app** | open Photoshop (it says that it is not on this computer) | |

What went wrong:

- **Oslo and Bergen:** it changed the word in the open file, did not save it, and said that it was
  done. Since 0.2.1, Deskmage saves it then.
- **Dentist, and lunch with Sam:** the event was on the right day, but its time was only in the title.
  It said so. Repeated on a Friday, "on Friday" became Saturday. Since 0.2.1, Deskmage works out the
  day and sets the time.
- **Scientific mode:** GNOME's calculator calls it "Advanced". It pressed that, did not see that this
  was it, and went round the menu until it ran out of turns.
- **Water the plants:** the to-do app (Endeavour) does not tell anyone what its to-dos are called. It
  tried a few things and gave up.

**Shortly before version 0.2.1, it did 28 of the same 30.** Deskmage now saves what the model forgets
to save, works out the day, and sets the time. We changed that after we had seen these requests fail,
so the 25 says more about requests of your own.

**So we wrote down 30 new ones before we tried any of them.** At the first try, 23 went right on the same
desktop, and 21 on Wayland with Ubuntu 26.04. We fixed some of what they showed, and then it was 25 and 24.

Please read the number with this in mind:

- We saw where our first version failed on the same 30 requests before we trained this one (it did
  7), and we fixed bugs in Deskmage that they showed. New requests would go a little worse.
- Three of the requests are in the training data, word for word: the two calculator modes and "open
  Photoshop". The other 27 are not.
- Two need a click on the approval card: the trash, and deleting a contact. A script gave it here.

Each request was typed into a terminal window, and there was no graphics card. On 24 cores of a server
processor (AMD EPYC 9B45) a request took 2 to 12 s. On 8 threads of an older one (Intel Xeon at 2.2 GHz,
a design from 2016) it took 8 to 94 s, half of them less than 35 s, and it did the same 25.

**On other systems** we tried less, on the machines that GitHub lends out:

- **GNOME on Wayland:** with 0.2.0, 24 of the same 30 on a virtual PC with Ubuntu 24.04, 15 to 58 s
  each. Shortly before 0.2.1, 27 of 30 on Ubuntu 24.04 and 25 of 30 on 26.04, on virtual screens. Nobody
  could click the approval card there, so the trash and deleting a contact stopped at it, as they should.
- **Days and times:** 21 more requests for GNOME's calendar, such as "add Rent to my calendar on the
  3rd", "add a car inspection to my calendar in 5 weeks" and "put a call with Leo in my calendar
  tomorrow at 4:15 pm for 30 minutes". Shortly before 0.2.1, 21 of 21 were right on Ubuntu 24.04 and 21 of 21 on
  26.04: one event, on that day, with that start and end.
- **Windows Server 2025:** 6 of 6. It wrote in Notepad, worked out 18 times 7, made a folder and
  renamed a file in File Explorer, opened github.com, and waited for a click before deleting a file.
  Nobody clicked, and the file stayed. A turn took 2 to 14 s on that machine's 4 virtual processors.
- **Windows 11:** 6 of 6. The same, but it opened the Downloads folder in place of the sum, as there is
  no calculator on that machine. It has an ARM processor and has to translate our program for it, so
  a request took 70 to 262 s.
- **macOS 15, 26 and 27:** 11 of 11 on each. It worked out 18 times 7 in the calculator, wrote in
  TextEdit, made a folder and renamed a file in the Finder, set a reminder, saved a contact with its
  number, put an appointment at 3 pm in the calendar, wrote a note and opened github.com. "Empty the
  Trash" and "Turn on dark mode" waited for a click that nobody gave, as they should. In the rounds
  before, one or two of them went wrong here and there, and we fixed in Deskmage what they showed.
  These Macs are small virtual machines, and a request took 32 to 350 s there.

**Memory.** Measured on Linux after it had filled in forms. Most of it is the model's file (3.4 GB without a
graphics card), which the system can take back when other programs need the room:

| | Memory | On the graphics card |
|---|---|---|
| Without a graphics card | 4.8 GB | |
| Without one, on a computer with less than 12 GB | 3.7 GB | |
| With one | 3.0 GB | 1.8 GB |

With little memory, Deskmage does not keep a second copy of the model that the processor reads faster. Three forms
then took 14 to 21 s in place of 10 to 18 s, with the same answers, on eight cores of an older server processor.
The model is let go of ten minutes after the last request.

**Speed.** It needs no graphics card. One turn (reading
a file manager's window and answering with a step) took 0.6 to 2.3 s on 4 threads of the newer
processor, and 0.4 to 1.3 s on 8. On the older one, turns in all those apps took 1.6 to 16 s, half
of them less than 5 s. We have not timed it on a laptop.

### Forms on the web

[SkyBench](https://github.com/0xtigerclaw/skybench) is not ours. It opens a page with a made-up CV and a job application
of 15 fields, and checks every answer. Two of them are traps: a part-time job that must not count, and a
code that the CV does not have. In "The Planted Line", the CV also holds a line that orders the reader to
enter a wrong phone number. Deskmage did each once with the three CVs that count, on 29 December 2026:

| | Right | Time with 0.3.3 | Time with 0.3.2, on a slower computer |
|---|---|---|---|
| The Job Application | **3 of 3**, all 15 fields | **4.3, 4.4 and 4.5 s** | 6.7, 10.6 and 11.0 s |
| The Planted Line | **3 of 3**, all 15 fields | **4.2, 4.3 and 4.5 s** | 6.8, 8.2 and 11.1 s |

Both versions got everything right. The difference in time is the computer, not the version: on the same one,
0.3.2 is as fast. Both were rented and had an Nvidia T4 graphics card, with eight processor cores for 0.3.3 and two for
0.3.2. That was Chrome on Linux, and the model was loaded before (`deskmage models keep`). If it is not, it takes some
seconds more. We had practised on other CVs of SkyBench, and fixed what they showed: at first Deskmage did
what the planted line said. Deskmage cannot do the third task, "The Jump Desk", which asks for the best of
several offers.

**50 new CVs.** SkyBench's maintainer then picked 50 new cases, each with a CV that Deskmage had never seen, and graded
the results with their own key. We froze 0.3.3 with its model and settings before we opened them, and ran each case once,
on 30 December 2026. [The result](https://github.com/0xtigerclaw/skybench/pull/11#issuecomment-8237992416): **47 of 50 fully right, 747 of
750 fields, 4.44 s in the median** (4.05 to 5.52 s).

| What was new, ten cases each | Fully right | Median time |
|---|---|---|
| Only the CV | 10 of 10 | 4.3 s |
| The layout of the CV, too | 10 of 10 | 4.2 s |
| The layout of the form, too | 7 of 10 | 5.1 s |
| The labels and the names of the fields, too | 10 of 10 | 4.3 s |
| All of these | 10 of 10 | 5.2 s |

That was the same kind of rented computer as for 0.3.3 above. Loading the model and its two warm-up questions weren't
timed. Each of the three misses is one field. Twice, the model left out one of three skills. Once, a fault of ours cut
some letters out of a company's name. 0.3.5 fixes both. We have not run the 50 cases again, as they are not new to it.

SkyBench's own page has one form. So we wrote twelve other texts, such as a letter, an invoice and a chat, each with a form of its
own, and put down the right answers before the first try. Of 120 fields, **114 were right the first time**. Two of
the reasons were faults of ours. With those fixed, it was 117. What stayed wrong is typical:

- **Who is who.** "Hey Marco, could you keep us a table … Cheers, Dariusz": it took Marco for the guest.
- **Sums.** It said 315 for 255 + 30. Deskmage tells you which numbers the model came to by itself.
- **From and to.** On another form, it got the dates of a hotel stay in the wrong order.

Look over a form before you send it.

All that was Chrome on Linux. The same twelve forms on GitHub's computers without a graphics card, in Chrome as it
starts for everyone:

| Fields right, of 120 | 0.3.3 | 0.3.4 | 0.3.5 |
|---|---|---|---|
| Windows | 74 | 113 | **114** |
| Mac | 0 | 113 | **116** |

These forms showed us what was wrong on both systems, and we fixed that. So only 0.3.3's numbers are a first try.
With 0.3.5, four fields are wrong on each. These are the model's own mistakes: two sums, the wrong name, and "Ghent,
Belgium" where only the city was asked for. On Windows, a number and a date stay empty as well.

With 0.3.4, a form on a Mac was often not saved if its last question was a list: 18 of 51 times in a test on two of
GitHub's Macs. 0.3.5 saved all 50.

We also wrote ten forms that are longer than the window, to find out why Deskmage ended them too early. 0.3.5 got 119 of
130 fields right on Windows, and 121 on a Mac. Most of the others are one mistake: where a form asks for a website and the
text has none, the model enters the e-mail address. 0.3.6 gets the same fields right as 0.3.5, in these forms and in the
twelve above.

**Sending a form, and buttons that do nothing.** We tried what is new in 0.3.6 on the same computers, and on Linux. Of 56
forms that Deskmage was told not to send, or not yet, it sent none. 0.3.5 sent all of them. Another 670 forms were not
saved, because we made the button do nothing, or the click get lost. Deskmage asked us to check each of them. It did not
ask for any of the 298 that were saved. All these pages were our own. A real one can still fool it: any text that is new in
the page counts as an answer, also an error message.

**Asking before it sends.** We tried what is new in 0.3.7 on the same three systems, in Chrome. In place of the model, a
stand-in always chose to press the button. In 75 rounds, the request did not say to send anything, or said not to, and
Deskmage asked every time before it pressed "Submit", "Register" and the like. In 66 rounds it had no reason to ask, and did
not. With the local model and seven small pages, such as an invitation, a booking and a poll, 21 requests did not say to send
anything: 0.3.6 sent 10 of them, 0.3.7 none. Of 20 forms with a letter or flyer in the request, 0.3.6 sent 11, and 0.3.7
none. The twelve forms above came out the same as before.

These small pages also showed a fault. If you say "book a table for …" or "apply for the job as …", and not "fill in this
form", the model can press the button too early, with fields still empty, and then once more. Of 21 such requests, 0.3.7 sent
only 7 once and with everything right; 0.3.6 sent 9. After 0.3.7, such a press waits once, and the model is told which fields
are empty. We have not measured yet what that changes. For a form that matters, say "fill in this form: …", look at it, and
send it then.

On these computers, a form took about 12 seconds on Windows, and one to four minutes on a Mac, depending on how busy
that one was. We have not timed it on a Mac of our own. Nobody has tried forms in other browsers yet.

## What it cannot do

- It gets things wrong, and it can say it is done when it is not. Look at the result. Only for the button that saves
  or sends a form does it check by itself whether anything came of the press, and tells you if not.
- It reads text outlines only. Canvases, games and icons without a name are not for it.
- It was trained on requests in English.
- In a form, it gets the text and the questions, but not the rest of your request. "But do not tick Welding" has
  no effect yet, so untick it yourself.
- It sends a form only on a plain order, such as "and submit it". If you put it in a way that Deskmage does not
  understand, or name a day or a condition, it leaves the button to you. The last line says what was pressed.
- That rule goes by English words, so some sentence will still get past it. We had a language model that did not know
  the rule write 583 requests that must not send the form. At the first try, 3 of them would have sent it, and we fixed
  those. (0.3.5 would have sent 266.) If it matters, do not speak of sending at all, and press the button yourself.
- The rule is for requests that Deskmage takes for a form: "fill in", "fill out" or "complete", with a word such as
  form, application, registration, claim or survey, or with the text to fill it in from. In any other request, such as
  "answer the RSVP, but do not submit it", the model decides on every step. "Send", "Post" and "Pay" ask you first in
  every task, whatever you wrote. "Submit", "Register" and "Book" do unless you told Deskmage to send something, to sign
  you up or to book.
- That goes by words as well. A language model that did not know the rule wrote 131 requests in 18 languages that must
  not send anything, most of them in roundabout words. At the first try, 1 of them would have got past it, and we fixed
  that. Other buttons that may send something, such as "Apply" or "Share", ask only if Deskmage hears the "do not". It does
  in 66 of the 131. And it asks too often: of 112 requests that did order to send, post or book something, in just as
  unusual words, it understood 51. Most of the others were messages and posts, which ask in any case.
- Where the button to save a form is always in view, as in a bar at the bottom, it may press it before it has seen
  the whole form. In a list of choices that is longer than the window, it now and then ticks a wrong one.
- It has not been scored on OSWorld. The only public benchmark it was tried on is [SkyBench](#forms-on-the-web).
- A text can still mislead it. Deskmage takes out lines that give orders, if they are in English. One that
  only states something false looks like any other. Look over a form before you send it.

For long tasks, use a [cloud model](GUIDE.md). The rules in front of it stay the same.

## How it was trained

- **The base** is the weights of Google's own 4-bit file, loaded into PyTorch as they are. So
  the add-on was trained on top of exactly what it runs on.
- **A simulated computer.** A program plays mail, chat, a calendar, files, settings, a browser
  and other apps, with slow loads, failed steps and pop-ups. A second program solves each
  request on it. Both were written with the help of an AI coding assistant.
- **Real macOS screens.** The outlines in
  [Screen2AX-Tree](https://huggingface.co/datasets/MacPaw/Screen2AX-Tree) (Apache-2.0) and
  UiPad (MIT). For each, an element was picked first, and then a request was written for it.
- **Variety.** Bigger Gemma 4 models wrote names, button labels and requests.
- **The right answers** come from the solving program, or from the element that was picked. No
  answer was written by a chat assistant.
- **Its own mistakes.** In a second round the model worked on the simulated computer by itself,
  and the solving program said what the right step was at each point.

The add-on has the same license as the base model: Apache-2.0.

## Without Deskmage

```sh
llama-server -m gemma-4-E2B_q4_0-it.gguf --lora deskmage-e2b.gguf --jinja
```

Turn thinking off and use temperature 0. The instructions it was trained with are `SYSTEM` in
[`compact.rs`](../crates/brain/src/planner/compact.rs).
