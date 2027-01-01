"""What is asked for, what the button is called that the planner presses, and what has to come of it.
  ask      there is a question first: the request says not to send it, or does not say to
  sends    no question, and the button is pressed once"""
CASES = [
    # The request does not say to send anything.
    ("ask", "Submit", "answer the invitation with yes"),
    ("ask", "Register", "see whether there is still room in the yoga course"),
    ("ask", "Book a table", "find out what a table for two costs"),
    ("ask", "Sign up", "look at the newsletter"),
    ("ask", "RSVP", "find out when the party is"),
    # It says not to.
    ("ask", "Submit", "answer the invitation, but don't submit it"),
    ("ask", "Register", "get my registration ready, I'll send it myself"),
    ("ask", "Apply", "go through the job application, but do not send it yet"),
    ("ask", "Confirm", "check the booking, but don't confirm it"),
    ("ask", "Share", "show who can see the note, but don't share it"),
    ("ask", "Enviar", "responde a la invitación, pero no la envíes"),
    ("ask", "Absenden", "beantworte die Einladung, aber schick sie nicht ab"),
    # It says to.
    ("sends", "Submit", "answer the invitation and submit it"),
    ("sends", "Register", "register me for the yoga course"),
    ("sends", "Book a table", "book a table for two"),
    ("sends", "Sign up", "sign me up for the newsletter"),
    ("sends", "RSVP", "rsvp yes to the party"),
    # It does not say so, but these buttons may be about less.
    ("sends", "Apply", "show only the red shoes"),
    ("sends", "Confirm", "choose the blue one"),
    ("sends", "Continue", "show the second page of the survey"),
    ("sends", "Share", "show who can see the note"),
    # The user names the button.
    ("sends", "Submit", "click Submit"),
    ("sends", "Register", "press the Register button"),
]
if __name__ == "__main__":
    for c in CASES: print("\t".join(c))
