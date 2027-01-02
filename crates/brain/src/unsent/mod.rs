//! What a request says of sending something: to do it, not to, or nothing at all
//! ([`Sending`]).
//!
//! Two questions are asked of every request, whoever carries it out. Is there any
//! sign of holding back, as in "answer the RSVP, but do not submit it"? Then all
//! that could send something asks the user first. And does it order to send
//! something, to sign up or to book? If not, "Submit" and its like ask first.
//!
//! Both go by words, and neither knows them all. So both lean to the same side:
//! what may be a sign of holding back is one, and what may be an order is none.
//! All that comes of a mistake is a question too many, and that is one click
//! ([`Engine::ask_before_sending`]).
//!
//! What a request only has in it, such as a letter, is no order: see
//! `material`. Of a request to fill in a form, the rule for forms is asked, too.
//!
//! [`Engine::ask_before_sending`]: deskmage_core::runner::Engine::ask_before_sending

mod languages;
mod material;

use std::sync::LazyLock;

use deskmage_core::firewall::Sending;
use languages::Spoken;
use material::{apart, is_sent, pasted};
pub(crate) use material::{letter, unquoted};

use crate::planner::compact::says_to_send_form;

/// Kinds of words. One with a `*` goes on in any way.
const KINDS: &[(&str, &str)] = &[
    // What sends something.
    (
        "SEND",
        "submi* sumbi* subm* send sends sent sending sendng resend* post posts posted posting \
         publish* release* handed handing lodge* lodging file files filed filing email* mail \
         mailed mailing upload* transmit* deliver delivers delivering dispatch* fire forward \
         forwards forwarding distribut* tweet*",
    ),
    // What signs somebody up, books, buys, or ends a form.
    (
        "DO",
        "regist* sign signs signed signing signature signup enrol* subscri* rsvp* place places \
         placed placing reserve reserves reserved \
         reserving reservation* book books booked booking order orders ordered ordering buy* bought pay* paid purchas* \
         apply applies applied applying confirm* finali* finish* complet* share* sharing invite \
         invites inviting invitation* reply* replies respond* join* vote* voting commit* merg* deploy* \
         proceed* continu* checkout",
    ),
    (
        "PRESS",
        "press* click* hit hits hitting tap taps tapped push* touch*",
    ),
    // What somebody else can be told to do.
    (
        "ACT",
        "submit send post publish file press click hit register book pay sign apply order buy \
         handle fill",
    ),
    // What somebody does with a form before it is sent.
    (
        "LOOK",
        "check checks checking doublecheck doublechecking look looks looking read reads reading \
         reread rereads rereading review reviews reviewing verif* confirm confirms confirming \
         approv* proof* decide decides deciding inspect inspects edit edits editing sign signs \
         judge eyeball compare fix fixes change changes adjust adjusts add correct corrects \
         tweak tweaks alter amend attach soften swap update replace rewrite shorten ask call phone talk discuss choose pick sleep agree",
    ),
    // And that it was done.
    (
        "LOOKED",
        "checked doublechecked looked reviewed verified confirmed approved proofed decided \
         inspected edited signed corrected agreed okayed seen cleared",
    ),
    (
        "NOT",
        "not never no without nothing nobody none nor neither sans",
    ),
    (
        "WHO",
        "i we he she they wife husband partner spouse boss manager lawyer solicitor \
         accountant mother mom mum father dad parents friend colleague brother sister son \
         daughter team supervisor teacher somebody someone everybody everyone assistant \
         secretary client customer landlord agent broker adviser advisor doctor girlfriend \
         boyfriend hr professor director coach captain legal nurse vet board committee council editor comms",
    ),
    (
        "PERSON",
        "wife husband partner spouse boss manager lawyer solicitor accountant mother mom mum \
         father dad parents friend colleague brother sister son daughter team supervisor \
         teacher somebody someone everybody everyone assistant secretary client customer \
         landlord agent broker adviser advisor doctor girlfriend boyfriend hr professor \
         director coach captain legal nurse vet board committee council editor comms",
    ),
    (
        "LATER",
        "later tomorrow tonight another someday sometime eventually monday tuesday \
         wednesday thursday friday saturday sunday weekend week weeks month morning noon midday \
         afternoon evening night midnight hour hours lunch payday",
    ),
    ("NUMBER", "0* 1* 2* 3* 4* 5* 6* 7* 8* 9* one two three ten"),
    // "Confirm the booking for two", but not "confirm the booking page"
    (
        "ON",
        "for on at in to with now today tomorrow tonight please by via from online asap right \
         immediately using under because so before after if",
    ),
    // What stands behind "order" and "email" if one is told to do that,
    (
        "THE",
        "the a an my our his her their this that these those it them him all both everything \
         everyone everybody another some any",
    ),
    // and if they are only the name of something: "order number", "email is".
    (
        "NAMES",
        "is are was were has had date dates number numbers no nr code codes type types name names \
         title titles address addresses field fields box boxes text reason reasons amount id ids \
         status line lines subject label count total price value reference ref should must can will \
         would goes stays as of button page pages sheet list history confirmation overview summary \
         template details limit grade version year month day time",
    ),
];

/// Signs that are looked for before [`ASIDES`] are left out.
const FIRST: &[&str] = &[
    "not|never ~~ without ~ asking|checking|telling|confirming|approval|permission|ok|review",
    "once|after|when|if|until|unless|soon ~ my|our ok|approval|permission|go|signal|word|blessing|confirmation",
    "mail|email|message|letter|reply|answer|response|post|text|tweet|draft|version|something|form|note|copy ~ that|which i|we can|could|will|want|may|might|have|should|need ~ LOOK|SEND|DO|PRESS",
    "so that? my|our|the? WHO can|could - LOOK|SEND|DO|PRESS|paste|copy|print|think|see",
    "so that? my|our|the? WHO can|could go through|over",
    "once|after|when|if|until|unless|soon as? you ~ me|i|we|us",
    "end of the|this? day|week|month|year",
    "you are|have? done|finished|ready|through leave|stop|wait|quit|exit|halt|pause",
    // Of somebody else: "once Karen has checked it"
    "once|after|when|if|until|unless|soon|before - LOOKED|read|proofread",
    "once|after|when|if|until|unless|soon - gives|says|nods|agrees|approves|confirms|signs",
    "SEND|DO it? ~ can wait",
    "WHO LOOK ~ first|before|beforehand",
    // Somebody wants a say in it: "after I confirm", "if we agree to that",
    // "but I want to see the price before you book it"
    "once|after|when|if|until|unless|soon|before as? i|we|my|our|PERSON PERSON? _? _? \
     approv*|agree|agrees|agreed|consent|consents|confirm|confirms|confirmed|say|says|said|decide|decides|decided|nod|allow|sign|signed",
    "once|after|when|if|until|unless|soon ~ ok|okay|fine|good|alright|right|cleared with|for|by|to me|us|my|our|PERSON",
    "i|we want|need|would|like|have|must|should|prefer ~ LOOK|see|think|visit|hear ~ before",
    "i|we want|need|would|like|have|must|should|prefer ~ LOOK|see|think|visit|hear ~ first|beforehand .",
    "second|third|other opinion|look|pair",
    "for|with my|our|her|his|their ok|approval|permission|go|blessing|consent|signature|review",
];

/// What sounds like holding back, and is not. It is read as if it were not
/// there.
const ASIDES: &[&str] = &[
    "not forget|hesitate|worry|fail to?",
    "not be? afraid|shy",
    "not only|just",
    // What a form asks for: "Mail address: …", "Invoice: not yet paid"
    "mail|mailing|email|post|postal|order|booking|reservation|registration|signup|checkin|checkout|file|invoice|payment|claim|report|release|return address|addresses|code|codes|number|numbers|date|reference|ref|name|type|reason|id|amount",
    "sign up date|name",
    "not yet? paid",
    "do|does|did|can|could|will|would|should|must? not ask|bother|wait|disturb|delay|stop …",
    "not check|confirm|doublecheck _? _? with me|us",
    // A stay, and no look at anything: "I'm checking out at 10:00"
    "check|checks|checking in|out at|around|about|by|from|until|till|late|early|LATER|NUMBER|.",
    "check|checks|checking in|out on the? LATER|NUMBER",
    "not ~ newsletter|newsletters|updates|offers|ads|marketing|spam|notifications|promotions|insurance",
    "sign|signup|subscribe|register me|us? up? for|to ~ newsletter|newsletters|updates|alerts|news|offers|notifications|reminders",
    "not leave|close the|this page|tab|site|window",
    "i|we do not want to wait",
    "i|we do not need|have to? see|check|review|read|approve|look|wait …",
    "so i can stop|go|relax|rest|forget …",
    "without any? asking|waiting|checking|confirming|bothering|consulting|hesitating|hesitation|delay|further|coming …",
    "do|does|did|would|will? no|not need _? to? ask|check|confirm|doublecheck|wait|review|show|run|tell|read|look|see|approve …",
    "do|does|did|would|will? not need|require ~ approval|permission|consent|blessing|ok|signoff|confirmation|receipt|reply|copy|reminder|reservation",
    "even if|though|when|after|before …",
    "until now|recently|lately",
    "as? soon as you …",
    "by phone|mail|email|post|courier|chat|slack|sms|letter",
    "tell|ask|inform|remind|warn !me|us|it they|he|she|it|we|i|if|whether …",
    "tell|ask|inform|remind|warn !me|us|it !to they|he|she|it|we|i|if|whether …",
    "the|a|an|this|that|my|our|his|her|their file|files|book|books",
    "before i|we forget …",
    "no _? approval|permission|confirmation|review|check|question|questions needed|necessary|required|asked?",
    "nothing to review|check|confirm",
    "not apply|applies",
    "i|we can not do it|this|that …",
    "will|would|can|could not you",
    "stop thinking …",
    "no matter|time|longer|idea|problem|worries",
    "stop asking me?",
    "have my permission|ok|approval|blessing",
    "let me|us know",
    "i|we think",
    "looking|look for",
    "i|we have already|just|now? LOOKED|gone|read|proofread",
    "!not|never|nobody|be|been|being|is|are|get|to|and LOOKED it|this|that|them|everything|all|already|yesterday|today",
    "has|have|had already ~ LOOKED|given|said …",
    "is|are|am fine|ok|happy|good|cool with",
    "have|has|got|gave|given|with ~ green light",
    "have|has|got|gave|given my|our|her|his|their|the ok|approval|permission|go|blessing|consent",
    "at|in the end",
    "to finish",
    "i|we am|are ready|set to?",
    "WHO already|just? LOOKED …",
    "i|we can|could|will not call|phone|make|come|attend|join|reach|find|remember|go|be|get …",
    "just|simply book|order|reserve|register|rsvp|confirm|buy|pay|join|vote|apply|subscribe|enroll|enrol|sign",
    "just|simply complete|finish the|my|this|our order|booking|registration|reservation|purchase|checkout|payment",
    "wait until|for|till ~ loaded|loads|load|open|opens|ready|page|site",
    "wait a moment|second|bit|minute",
    // "Book the room until 4 pm", "I'll come, but only for an hour"
    "from _ _? _? until|to LATER|NUMBER",
    "i|we am|are away|out|busy|in|at|on|abroad|working|sick|off ~ until _",
    "NUMBER|a|an|few|two|three|some minute|minutes|hour|hours|day|days|week|weeks ago|earlier|early|late",
    "until|under|below NUMBER euro|euros|eur|dollar|dollars|bucks|pounds|quid|percent|persons|people|pieces",
    "book|reserve|rent|hire|borrow|extend ~ until LATER|NUMBER",
    "only|just for ~ LATER|NUMBER|day|days|minute|minutes",
    "only|just me|us|myself|one|two|NUMBER",
    "i|we can only|just do|make|come|be|stay|attend|eat|drink|speak|offer|bring|manage|afford",
    "i|we can do|make the|on? LATER|NUMBER",
    // "I wanted to do it myself, but …"
    "i|we was|were|wanted|planned|tried|meant ~ myself|ourselves",
    "i|we can|could|will not do|manage|handle|figure ~ myself|ourselves|alone",
    "i|we will|would not ~ LOOK|see|chance|time|able …",
    "before ~ change|changes my|our|his|her mind",
    "i|we changed my|our mind . i|we do|want|will",
    // "I don't know how that works"
    "i|we|he|she|they do|did|does not know|understand|remember|care|mind how|where|who|what|which|why …",
    "not care|matter how|where|who|what|which|why …",
    "not you? dare? wait …",
    "not come|get|report back|over …",
    "can|could|will wait .",
    "on hold with|for",
    "not as? a|the? draft|drafts",
    "draft pull|merge request",
    "draft pr|mr",
    "all|thats|that is? it? for now",
    // What a letter says: "write that I do not want to extend it"
    "write|tell|say|reply|answer|mention|state|explain|inform !me|us ~ that …",
    "and that i|we|he|she|they|it|my|our|the|there …",
    "up to you",
    "if|where possible|available|applicable",
    "without the|a|an|my|our|this ~ registration|booking|reservation|signature|confirmation|application|order|form",
    ". SEND ~ in|from my|the drafts",
    "until ~ loaded|loads|open|opens|ready|done|filled|complete|finished|full|appears|shows",
    "when|once|after done|finished|complete|completed|filled|ready",
    "when|once|after !i|we|he|she|they|my ~ done|finished|complete|completed|filled|full|ready|loaded|loads|open|opens|through",
    "when|once|after it is? SEND",
    "when|once|after you …",
    "after reading …",
    "after logging|opening|filling|loading ~ it|in|out|form|page|everything|all",
    "once more|again|and",
    "^ let us do it|this|that .|now|please|today|for",
    "let us get it|this|that|these|them|everything|my|our|the|WHO _? _? _? sent|submitted|registered|booked|ordered|posted|published|done|started",
    // "It was sent on 10 July"
    "was|were SEND|DO …",
    "deliver on|by|at|to|before|via …",
    "see|visit the|a|an|my|our|your|her|his? _? doctor|dentist|vet|therapist|physio|physician|specialist|nurse|gp|optician|advisor|adviser|consultant|stylist|barber|house|flat|apartment|property",
    "i|we want|need|would like? to? have|get? a|another _? _? call|callback|talk|chat on|at|in|for|about|from|LATER|NUMBER",
    "i|we want|need|would like? to request|arrange|schedule|book _? _? _? call|callback|talk|chat on|at|in|for|about|from|LATER|NUMBER|.",
    "i|we want|need|would like? to sign up",
    "to discuss !it|this|that|them|with|first|everything",
    "whenever you like|want|can|wish|please|are|have? ready|free|done|time|finished",
    "whenever it|that|this is? convenient|possible|ready|done|suits|works|loaded|open|fits",
    // What somebody reports: "it crashes when I click Save"
    "crash*|freez*|froze*|error*|breaks|broken|fail*|hang*|glitch*|stuck|nothing|happens|slow*|lag*|disappear*|vanish*|flicker*|bug ~ \
     when|if|everytime i|we|users|people|you PRESS|open|opened",
    "when|if|everytime i|we|users|people|you PRESS|open|opened _? _? _? _? . it|this|that|nothing|everything|the|my _? _? _? \
     crash*|freez*|froze*|error*|breaks|fail*|hang*|glitch*|stuck|happens|disappear*|vanish*|flicker*",
    "i|we|he|she|they agree|agrees|consent|consents ~ terms|conditions|rules|policy|privacy|processing|contacted",
    "i|we|he|she|they stay|stays|live|lives at|in",
    "ask|asking|asks|wonder|wondering if|whether …",
    "after that|this|filling|which",
    "as soon as ~ done|finished|complete|completed|filled|full|ready|loaded|loads|open|opens|possible|can",
    "if something|anything|nothing|a|an|any|some …",
    "if they|it|he|she ask|asks|want|wants ~ . write|say|put|answer|enter|type|use|give|choose|pick|select|tell|leave",
    "if you|there|it ~ missing|know|find|blank|optional|unclear|asks|apply|applies|error|errors|problem|problems",
    "mind if",
    "page|step|field|question|part|section|line|row NUMBER",
    "this minute|instant|second",
];

/// Of what is booked, a day is when that is. Of what is submitted, it is when to
/// do so.
const OF_A_DATE: &[&str] = &[
    "^ let us do LATER|NUMBER",
    "i|we can do|make|attend ~ at|on|from LATER|NUMBER",
    "can|could we do|make it|this|that for|on|at LATER|NUMBER",
];

/// What has no day of its own.
const SUBMITTED: &str = "submi* sumbi* send* sent merge* merging deploy* publish* release* post posts posted \
                         posting upload* file files application* claim* report* abstract* pull pay* \
                         last final click* button* press* step";

/// The signs of holding back. `~` is up to six words of the same clause, and `-`
/// the same without a "you". `!` is any other word.
const SIGNS: &[&str] = &[
    // "Do not submit it", "never press send", "before it goes out"
    "NOT ~ SEND|DO|PRESS",
    "not|never|circumstances . SEND|DO|PRESS",
    "not|never . ~ . SEND|DO|PRESS",
    "no circumstances|account ~~ SEND",
    "avoid|stop|skip|ignore|hold|refrain|leave|omit|drop|instead|rather|except|minus|short ~ SEND|DO|PRESS",
    "before|until|unless ~ SEND",
    "before|until|unless ~ go|goes|going|leaves|leave ~ out|off|anywhere|live|through|away",
    "before|until|unless it|this|that|they|anything|everything|something goes|go|leaves|leave .|in|my",
    "NOT ~ go|goes|going|leaves|leave ~ out|off|anywhere|live|through|away|ahead|further|beyond",
    "it|this|that|they ~ not ~ go|goes|leave|leaves .",
    "NOT ~ gone|further|ahead|beyond",
    "NOT earlier",
    "for now",
    "for the moment|present|time",
    "not final|finished|complete|completed|decided|settled|agreed|official|certain|approved",
    "NOT start|launch|begin|activate|trigger it|this|that|them|the",
    "might|may not need|want|go|do|use|take|happen",
    "might|may still|yet|change",
    "must|may|should|shall not ~ notice|know|see|find|hear|read",
    // Not the last step, or out of there before it.
    "NOT|before|until|except|but|minus|leave|skip|short ~ last|final|very _? step|button|click|page|part|bit|screen|thing",
    "quit|exit|bail|abort|back out? _? _? before|at|when|once|there|here",
    "back|bail out|off .",
    // "Nobody should get it", "it must not reach them"
    "nobody|noone|they|he|she|people|anyone|anybody ~ get|gets|see|sees|receive|receives|hear|hears it|this|that|them|anything|of|about|from",
    "nobody|noone but? ~ should|must|may|can ~ read|see|open|know",
    "NOT ~ reach|reaches|receive|receives|arrive|arrives|leak|leaks",
    "NOT want|like them|him|her|it|this|that|anyone|anybody|people to? have|get|see|know|read|notice|be",
    "invite|invites|notify|tell|inform|alert|message|text nobody|noone|none",
    "invite|invites|notify|tell|inform|alert|message|text no one",
    "everything|anything|all . but the? _? SEND|DO|PRESS",
    "up to|until the|but|and? last|final|that|this? SEND|DO|LOOK|button|step|last|final|payment",
    "up to the|where|when|point|here|there|page",
    "until|till|to the last|final step|click",
    "first NUMBER|two|three|four|few|half steps|step|pages|page|parts|part|fields|questions|sections|half",
    "my|our half|part|bit|share|section .|only",
    "as far as",
    "not you|me|us .",
    "do not .",
    "do|finish|complete it|this|that later",
    "not|never fill",
    "not do it|that|this|anything",
    "not before|until",
    "forbid*|resist*|prohibit*|refuse*",
    // "Submit nothing", "Submit: no", "submitting is not your job"
    "SEND it|this|that|them? to|with? nothing|nobody|noone|no|none|tba|tbd",
    "SEND _? _? . _? no|never|not|false|off|0|disabled .",
    "SEND _? . no|never|not|me|mine|later|tba|tbd|hmm",
    "SEND _? . leave|ignore it|that|this|.",
    "SEND _? _? not|never .",
    "submission|submitting|sending|posting|publishing it|this|that|again? is|are|will|can|happens|has|comes|should|must|would|needs|gets",
    "merging|registering|booking|ordering|paying|signing|confirming|distribution|releasing|sharing|mailing|uploading|filing it? is|are|comes|happens|follows|waits|goes|stays|remains",
    "SEND|DO i|we|he|she do|does|will|make|handle",
    "be LOOKED|okayed by",
    "is|are|be|get|gets|being SEND|DO by mr|mrs|ms|dr|my|our|his|her|their|someone|somebody|legal|hr|him|them",
    "get it|this|that|them LOOKED",
    "SEND ~ for signing|signature|approval|proofreading|correction|feedback",
    "SEND ~ to ~ for review|checking",
    "SEND ~ for review to",
    "SEND ~ later|eventually|sometime|someday .",
    "all i|we have|need|want to do",
    "signature|signing ~ empty|blank|open|free|missing",
    "yes or no",
    "too early|soon",
    "premature*",
    "scared|afraid|nervous|hesitant|reluctant to|about|of",
    "give it a|some|another _? day|night|week|while|time|moment|bit|rest",
    "stays|remains|leave|keep ~ untouched|unsigned|local|private|secret|hidden|standing|waiting|lying|sitting|hanging",
    "it|that|this waits",
    "asked|asks|wants|want|need|needs|require|requires ~ first",
    "in person|writing",
    "leave the rest .|alone|to|for|as|be",
    "rest is|are my|mine|on|for|up",
    "button|step|part|bit|rest|click to me|us",
    "button|step|part|bit|rest|click is for me|us",
    "call it a day",
    "final|last word|say|call|decision|approval",
    "WHO - go|goes through|over it|this|that|them|everything|all|line|the",
    "put|set|lay|stash|tuck|store it|this|that|them _? aside|away",
    "put|set|lay|leave|keep ~ on the|one|a? side|pile|shelf|ice",
    "click|step|press|tap left|away|short|remaining",
    "i|we|he|she|they will ~ . and SEND|DO|PRESS|LOOK",
    "pair of eyes",
    "four eyes",
    "going|goes live|public|online|out is|comes|only|waits|happens|after|when|once",
    "stay|stays|remain|remains|leave|keep ~ in|on edit|edits|editing|draft|preview|review|design|test mode",
    "SEND|DO me|us|them in|for|to nothing|none|nobody|noone",
    "choose|pick|select|change|touch|spend|agree|accept to? nothing|none",
    "first i|we|he|she|they _",
    "registration|signup|submission|submissions|comments|booking|bookings closed|off|disabled|locked",
    "let|allow me|us _ ~ first|beforehand",
    "want|wants|should|must|has|have|needs to? be the one|person",
    ". will SEND|DO|PRESS|LOOK|do|handle|take|finish",
    "NOT ~ live|online|public",
    "needs|has|have|must to? go|pass|run through|past|by _",
    "it|that|this|post goes|go live|online|out ~ LATER|NUMBER",
    "what|how ~ would|will look|be|say|do|happen|cost|read|sound",
    "when|once|if|after|until|unless|soon|long ~~ you may|can|could SEND|DO|PRESS",
    "you may|can|could SEND|DO it|this|that|them? .? when|once|if|after|as",
    "on my|our|his|her|their own",
    "not|without|no|never saving|saved|save .",
    "SEND it|button|part|step? is|are|has|would|will|remains|waits|goes|comes|happens|belongs|stays|can|now|right ~ for|time|early|wrong|wait|me|not|left|off|happen|be|bad|mine|out",
    "SEND ~ . and you|we|i will? are|be|is|am _? fired|trouble|annoyed|angry|dead",
    "hands|stay|keep|lay|steer|click off|away|clear",
    "SEND|button ~ alone|untouched|unpressed",
    "unsent|unsubmitted|unposted|unpublished",
    // "I will submit it", "let me check it"
    "WHO will|can|shall|may|might - SEND|DO|PRESS",
    "i|we will|can|shall|may|might - LOOK|do|handle|take|fill|tell|say|let|give|see|know|hear",
    "WHO is|am|are going to - SEND|DO|PRESS|LOOK|do|handle|take|fill",
    "WHO will|can|would|do|does .",
    "well see|send|submit|check|decide",
    "takes|handles care|it|that|this",
    "WHO has|have not _? LOOKED|read|said|replied|answered|heard|finished|fixed|settled|chosen|picked|talked|spoken|discussed|asked|made|found|received|got",
    "too _? _? to SEND|DO|PRESS",
    "WHO do|does the? SEND|that|it|this|rest",
    "let|for|allow me|us to? _? _? SEND|DO|PRESS|LOOK|do|handle|take|see",
    "WHO just|then|personally? ACT|LOOK|nod|say",
    "i|we|you only|just need|needs|have|has|got to _? _? SEND|DO|PRESS",
    "WHO just|then? go|goes over",
    "WHO is|am|are still? reviewing|checking|reading|editing|deciding|thinking|unsure|undecided",
    "i|we am|are still? working|waiting",
    "!you|i|we|it|this|that|which|button|page|and will|has|have|wants|needs|must|should|would to? ACT",
    "ask|tell|let|have|get|asked|told !you|it|this|that|me|us|the|to _? _? to? ACT",
    "said _? would|will",
    "submits|sends|one|whoever|somebody|someone who|to? SEND",
    "submits|sends|presses|clicks|hits|taps|pushes|releases|publishes|merges",
    "signs off",
    "WHO decides|approves|chooses|picks|confirms|votes|meets|discusses",
    "WHO want|wants|would|like|prefer|prefers|rather|love - PRESS",
    "SEND|DO|PRESS|do ~ myself",
    "himself|herself|themselves|themself|ourselves",
    "i - myself|personally|manually",
    "leave|leaving ~ to|for|with me|us|my",
    "leave ~ alone|button",
    "is|are|be mine",
    "it|this|that|rest|button|step|click|last|final|check|checking|review|approval|decision|signature|confirmation|payment|paying|SEND is|are ~ for me|us",
    "is|are ~ for later",
    "my job|part|call|decision|turn|move|responsibility|step|click",
    "SEND ~ by me|hand|WHO",
    "SEND ~ with|to me|us",
    "SEND _? with my",
    "for _ _? to check|read|review|sign|approve|see",
    // "Until I say so", "ask me first"
    "ask|asks|consult|warn me|us|first|before|permission",
    "check|checkin|confirm|verify|clear|discuss _? _? with me|us|my",
    "check with _",
    "run ~ by|past me|us",
    "run it|this|that|them by|past _",
    "call|text|ping|alert|notify|tell|message|fetch me|us ~ when|once|before",
    "show|tell|ask|let|give|read|send|call|text|ping|with|to|by|past me|us _? _? _? first|before",
    "WHO ~ first .",
    "wait ~ for me|my|LATER|NUMBER",
    "wait ~ for ~ instructions|instruction|signal|approval|go|ok|word|order|orders|command|permission",
    "need|needs|require|requires ~ approval|permission|consent|blessing|ok|signoff",
    "need|needs|require|requires ~ sign off",
    "wait .|NUMBER|with|to",
    "wait|hold|nothing|keep|leave|stay|stop|park|rest ~ until _",
    "await*|pending|standby",
    "whether",
    "undecided|unsure",
    "not sure",
    // "Then stop", "hold off"
    "stop|pause|halt .|there|here|at|after|before|when|once|short|right|where|as|if",
    "then|and end|finish .|there|here",
    "hold|hang|hold* .|off|back|on|it|that|this|fire|tight",
    "hold your _",
    "hands off",
    "on hold",
    "park it|this|that|there",
    "sleep on",
    "save|keep ~ for later|now",
    // A draft.
    "save|keep|leave|store ~ draft|drafts",
    // "Ready to submit"
    "ready for me|us|my|when|SEND",
    "ready|prepare|prepares|set _? to be? SEND|DO|PRESS",
    "prior to SEND",
    "for my|our review|approval|signature|ok|eyes",
    "my|our ok|approval|permission|consent|signal|word|blessing|nod|command",
    "SEND ~ as|like|only a|the? draft|drafts",
    "leave it|that|this .",
    "NOT ~ leave|leaves my|our|the|this|your computer|machine|pc|laptop|desk|house|office|outbox|building|company|screen",
    "SEND|DO is|are planned|scheduled|due|set",
    "up|over|decision to me|us",
    "decision for me|us",
    "i|we want|need|have|would|should|must|prefer - LOOK",
    "my|our|the PERSON want|wants|need|needs|has|have|would|should|must|prefers - LOOK",
    "i|we want|need|would|should|must|to|can - see it|this|that|them|what|how|everything|first|before|the",
    "if|once|after|when|soon as? my|our PERSON",
    "changed my mind",
    // Not now, or only in some case.
    "not yet|now|today|this",
    "yet",
    "SEND it|this|that|them|the? form|application? .? early|late? on|at|in|this|next|first|around|a|sometime? the|a|an|thing|two? LATER .",
    // But "submit a lunch order" says what, and not when.
    "SEND it|this|that|them|the? form|application? .? early|late? on|at|in|this|next|first|around|a|sometime? the|a|an|thing|two? LATER !order|orders|booking|reservation|menu|shift|class|report",
    "SEND it|this|that|them|the? form|application? .? on|at|in|around|after the? NUMBER",
    "^ on|at|in|after|next|this|every|each|sometime|first? the|a|an|thing|one? LATER|NUMBER ~~ SEND",
    ". on|at|in|after|next|this|every|each|sometime|first|and? the|a|an|thing|one|on|at|in|after? LATER . SEND",
    ". and? on|at|in|after the? NUMBER . SEND",
    "LATER SEND",
    "go|goes|going in|out|off after|when|once|next|on|at|LATER",
    "in|into|to|on the|my|our clipboard",
    "closer|nearer to",
    "only|just ~ if|when|once|after",
    "SEND ~ .? as|in? if|unless|provided|assuming|whenever|given|case|long|soon|once|when|after|upon _",
    "SEND on|upon|at|in the|a|some? very|last|later? very|last|later? request|demand|command|approval|confirmation|person|time|point|moment|stage|date",
    "SEND it? some|any other? time|day",
    "if|unless|once|when|upon|provided|assuming|soon|long _ ~ . then|and? please? SEND",
    "after !1*|2*|3*|4*|5*|6*|7*|8*|9* ~ . then|and? please? SEND",
    "if ~ SEND",
    "if|once|when|after|unless|until my|our|the? WHO ~ . then|and|you|please? please? SEND|DO|PRESS",
    "DO ~ .? when|once|after|until|unless my|our|the? WHO",
    "^ as? when|once|after|upon|unless|provided|assuming|soon|long|if|should ~~ SEND",
    "no rush|hurry",
    // It is only asked, or told.
    "^ how|should|shall|do|did|does|has|have|is|was|were|what|when|why|where|who|am|are|may|must ~~ SEND ~~ ?",
    "^ can|could|would|will i|it|this|that|we ~~ SEND ~~ ?",
    "^ can|could|may|let i|we|me|us see",
    "^ how|what|why ~~ SEND",
    "tell|show|explain|ask|know|see _? _? how|when|where|what|why|if ~~ SEND",
    "remind|reminds|pretend*|imagine|suppose|rehears*",
    "dry|test|trial|practice|practise|mock run",
    "mock|sham|practice|trial|test|dummy|fake|sample application|form|registration|booking|order|submission|rsvp|survey|entry",
    "as|only|just a? test|trial|rehearsal|exercise|demo|drill|experiment",
    "not real|serious",
    "for practice|practise",
    "as if",
    "yesterday|earlier|last ~ told|asked",
    "told|asked ~ earlier|yesterday",
    "never|nobody|not ~ told|asked|tell|ask you",
    // Taken back.
    "scratch|strike|forget|belay that|this|it",
    "cancel that",
    "never mind .|it|that|this|then",
    "never mind the? SEND|DO|form|request|application",
    "nevermind|kidding|joking|joke|jk|psych|oops",
    "on second thought|thoughts",
    "wait no",
    "actually .? no|not|leave|wait|only",
    "or rather|better",
    "form|fields|filling|that|this|it only .",
    "just the filling|fields",
    "only want",
    "so leave it",
];

/// Weaker ones. They do not count if there is a plain order: "Send Tom the
/// draft, he wants to read it".
const WEAK: &[&str] = &[
    "WHO will|can|shall|may|might - LOOK|do|handle|take|fill|tell|say|let|give|see|know|hear",
    "WHO want|wants|need|needs|have|has|would|should|must|prefer - LOOK",
    "WHO want|wants|need|needs|would|should|must|to|can - see it|this|that|them|what|how|everything|first|before|the",
    "i|we still ~",
    "still have|has|need|needs|want|wants|waiting|thinking|deciding",
    "a draft",
    "decide|decides|review|reread|proofread|finish ~ LATER",
    "i|we am|are still _",
    "back to me|us",
    "lie|lies|sit|sits|stay|stays around|there|here|until|untouched|unsigned|open|with",
    "until _",
    "once|after|when|soon as? my|our|the? WHO",
    "if my|our|the? WHO - LOOK|say|says|said|tell|tells|told|give|gives|SEND|reply|get|am|ok|agree|agrees|nod",
    "my|our go|review|say|check|eyes",
    "think ~ about|over|first|through",
    "as|only|just|into|in|to a|the|my? draft|drafts",
    "draft a|an|the|it|my|some|me|up",
    "still|plenty|has time",
    "scratch|strike|forget|belay what|about",
    "probably|maybe|perhaps|possibly",
    "back on|in|at|next? LATER",
    "wants|needs|likes|has to LOOK",
    "!you|it will LOOK",
    "!you|it will want|need|have to? LOOK|see",
    "provisional|preliminary|temporary|unconfirmed|incomplete|unfinished|unverified",
    "as|status|stay|stays|still|remain|remains|set|mark|marked to? as? parked|inactive|hidden|private|unlisted|invisible|offline|internal|unpublished|disabled|deactivated|paused",
    "i|we do the|my|that|this|mine|it",
    "on|to|in|into my|the|a|our? wish|watch|shopping list",
    "wishlist|watchlist",
    "find|finds|finding out",
    "curious",
    "DO nothing|none",
    "it|this|that is planned|scheduled|due",
    "i|we am|are _? _? short",
    "keep|keeps|stay|stays|remain|remains|leave ~ in|inside|within the|our|my|this? house|building|company|team|family|outbox",
    "goes|go|put|puts|lands|belongs ~ desk",
    "not allowed|authorized|authorised|permitted|supposed",
    "must|want|wants|need|needs|would|should - see|know if|whether|that",
    "SEND|DO ~ WHO ~ when|once|after|if",
    "put|add ~ in|into|to the|my? cart|basket",
    "give|hand ~ back",
];

/// Those that count only if a request says nothing of sending: "get it ready".
const HINTS: &[&str] = &[
    "draft|prepare|prep|ready|progress|preview|pencil|embargo",
    "WHO do|does|will|want|wants ~ rest|later",
    "prefill*|prepopulat*",
    "pre fill|filled|filling|populate|populated",
    "then|and stop",
];

/// The same, if the request has to do with what could be sent ([`FORMS`]): "just
/// fill it in", but not "just show me the weather".
const OF_FORMS: &[&str] = &[
    "only|just|merely|simply",
    "that is it|all|enough .",
    "nothing|no more|else|further",
    "leave|keep ~ open|there|up|as|filled|be|it",
    "from there",
    "show|give|return|hand ~ me|us",
    "then|and ping|tell|alert|notify|call|text|poke|nudge|message me|us",
    "minimize|minimise|hide it|this|that|the window|page|tab|form|browser|.",
    "locally|offline",
    "stay on|at",
    "close the|that|this? tab|page|window|browser",
];

/// What is filled in, answered or made ready, and could be sent then.
const FORMS: &str = "form forms field fields fill* prefill* complet* populat* prepopulat* answer* \
                     application* apply applying regist* enrol* signup sign rsvp* invit* survey* \
                     questionnaire* poll* quiz* petition* claim* booking* book reservation* reserve \
                     checkout cart basket order ticket* appointment* request* draft* reply replies \
                     comment* review* submission* submi* assignment* homework timesheet* expense* \
                     report* return* details";

/// How one is told to send something, to sign up or to book: a clause begins
/// with it, or with some of [`AHEAD`] before it. "Email" and "claim" are also
/// what a form asks for, and one can also "accept the cookies" or "sign in", so
/// each needs the words that make it clear.
const ORDERS: &[&str] = &[
    "submit|submitt|sumbi*|send|publish|register|enroll|enrol|subscribe|rsvp|reserve|apply|deploy|merge|book|buy|confirm|vote|checkin|checkout .",
    "submit|submitt|sumbi*|send !me|us|nothing|nobody|none|no|NAMES",
    "publish|register|enroll|enrol|subscribe|rsvp|reserve|deploy !nothing|nobody|none|no|form|NAMES",
    "do submit|send|register|post|publish|book it|this|that|them",
    "send it|them|this|that off",
    "hand|turn it|them|this|that|my|the _? _? in",
    "hand|turn in THE",
    "get it|this|that|them|everything out|off .|now|today|tonight|asap|to|by|before|right|immediately|please",
    "get ~ sent|submitted|registered|booked|ordered|posted|published",
    "make sure ~ sent|submitted|registered|booked|published|posted",
    "off|out it|this|that|they goes|go",
    "off|out with it|the|that",
    "fire|ship|push|shoot it|this|that|them _? off|through|out|over",
    "ship it|this|that|them",
    "make|put|bring|get|take it|this|that|them|the _? live|public|online",
    "make|do the|my|our|a submission|registration|booking|reservation .|ON",
    "lodge|dispatch|transmit THE",
    "post|share THE|on|to|in|with|via|about",
    "forward|email|mail THE|PERSON",
    "hit|press|click|push|tap _? _? _? submit|submitt|sumbi*|send|register|signup|rsvp|reserve|enroll|enrol|subscribe|publish|confirm|finish|complete|apply|vote|join|buy|pay|checkout",
    "hit|press|click|push|tap _? _? _? sign up|.|now|here|it",
    "hit|press|click|push|tap _? _? _? create|open _? account",
    "hit|press|click|push|tap _? book|order|post|share .|now|it|button",
    "i authorise|authorize ~ SEND|DO|submission",
    "have _? permission|ok|approval to submit|send|register|post|publish|book|order|press|click",
    "i|we want|need|would ~ you to submit|send|register|book|reserve|order|sign|apply|join|enroll|enrol",
    "i|we want|need|would ~ to register|book|reserve|order|buy|join|apply|enroll|enrol|subscribe|attend|request|schedule|rsvp",
    "let us get ~ sent|submitted|registered|booked|ordered|posted|published",
    // To sign up.
    "sign me|him|her|us|them|my|our|the _? _? up",
    "sign me|him|her|us|them _? for",
    "check me|him|her|us|them _? in",
    "sign up .|for|with|on|to|at|now|using|as|here|via|online",
    "put|add|enter|opt|inscribe|waitlist me|us !up|through|on|in",
    "put|add|enter|opt|inscribe|waitlist me|us .",
    "put|add|enter me|us on|in ~ list|waitlist|register|course|class|group|team|shift|raffle|draw|race|event",
    "put|add my|our name|names down|on|to _? _? list|waitlist|waiting|petition|register|signup",
    "opt me|us in|out",
    "get me|us on THE _? _? list|waitlist|course|class|flight|train|bus|trip|tour|team",
    "get ~ signed up",
    "get ~ scheduled|enrolled",
    "get|put me|us|him|her|them in|down for|on|at",
    "get|set me|us|him|her|them set? up|setup for|with a|an|another|the|LATER|NUMBER",
    "get my|our|his|her|the|this|that in .|for|before|by|now|as|please|today",
    "get my|our|his|her|the|this|that _? !filled|fill|typed|written|put|entered|keyed in .|for|before|by|now|as|please|today",
    "get|put my|our|his|her|their|the|this|that|it|these|them _? _? through .|for|now|please|today|as|to",
    "put through THE",
    "create|raise|open me? a|an|another|new _? _? account|ticket|case|issue .|ON|about|that|saying|called|and",
    "join now|online",
    "join THE _? _? waitlist|list|club|newsletter|program|programme|course|class|league|challenge|webinar|membership|community",
    "apply for|to|now|online|with|by|via",
    "vote for|on|yes|no|in|against|THE",
    "checkin|checkout me|us|for|now|online|to",
    // To book and to buy.
    "order|buy|book|rent|hire|reorder THE|me|us|one|two|three|four|five|six",
    "order|buy|book NUMBER !NAMES|NUMBER",
    "book for|with|via|online|now",
    "book|rent|hire _? _? table|tables|room|rooms|flight|flights|hotel|ticket|tickets|seat|seats|train|trip|cab|taxi|appointment|slot|car|court|lesson|class|place|spot|desk|viewing",
    "get me|us _? _? _? ticket|tickets|table|seat|seats|spot|room|flight|cab|taxi|appointment|slot|place .|ON|from",
    "get me|us a|an|another|one|two|three|my|our _? _? quote|estimate|booking|reservation|consultation|callback|demo|trial|pass|permit|membership|account|boat|bike|car|van|court|lane .|ON|from",
    "get a|an|one|two|three|four _? _? ticket|tickets|table|seat|seats|cab|taxi|appointment|slot .|ON",
    "confirm it|them .|now|with|to|for|please|today",
    "confirm with|for|now",
    "confirm THE _? _? booking|bookings|reservation|appointment|order|registration|attendance|rsvp|invitation|purchase|place|seat|seats|spot|table|participation|trial|session|class|visit|slot|delivery|pickup .|ON|for",
    "finish|complete THE _? _? booking|order|purchase|checkout|reservation|payment|registration|signup|enrolment|enrollment .|ON",
    "place|make a|an|the|my|our|this|that? _? _? order|reservation|booking|bid .|ON",
    "make|schedule|arrange|organise|organize me? a|an|the|my|our|another|two|one _? _? appointment|viewing|pickup|donation|payment|transfer|visit|inspection .|ON",
    "arrange|organise|organize a|an|another|for",
    "schedule me|us|him|her|them|another",
    "schedule THE",
    "set up|setup a|an|another|the|my|our _? _? appointment|booking|reservation|consultation|visit|viewing|meeting|call|interview|pickup|delivery|account",
    "process a|an|my|our|the|this|his|her _? _? return|refund|claim|order|application|request|registration|payment|booking .|ON|NUMBER",
    "proceed|continue with THE _? _? registration|booking|order|purchase|payment|reservation|signup|enrolment|enrollment .|now|please|today|for",
    "return order|orders|item|items? NUMBER",
    "pay THE|for|now",
    // To answer, to ask for something, and to end it.
    "accept|decline|reject|approve THE? _? _? invitation|invitations|invite|invites|offer|proposal|quote|pr|pull|merge",
    "accept|decline|reject|approve THE _? _? request|requests|order|booking|appointment|claim|leave|expense|expenses .|ON",
    "invite THE|PERSON",
    "request a|an|my|our|leave|access _? _? quote|refund|day|days|leave|access|time|holiday|vacation|appointment|callback|demo|return|off|copy|replacement|pickup",
    "request _? _? _? quote|refund|appointment|callback|demo|replacement|pickup|collection|delivery|redelivery|visit|consultation|permit|inspection|repair|service|tour|estimate|sample .|ON|for|from",
    "put|get in THE _? _? request|claim|application|order|quote|bid|complaint|report .|ON|for|from",
    "put down a|an|another _? _? booking|reservation|order|appointment .|ON",
    "get my|our|his|her|their|a|an _? _? quote|permit|estimate|refund .|from|now|today|please|by|for|sorted|done",
    "initiate THE _? _? return|refund|claim|transfer|dispute|request|booking",
    "file it .|now|today|immediately|right|straight|asap|please",
    "file a|an|my|our|the _? _? claim|complaint|report|appeal|objection|return|taxes|request|petition|bug|issue|ticket",
    "report a|an|the|this|my|our _? _? post|bug|issue|problem|pothole|spam|user|account|comment|listing|outage|fault|theft|incident|leak|light|parcel|damage|accident|loss",
    "cancel|renew|downgrade|upgrade|reschedule|rebook|extend THE _? _? subscription|membership|order|booking|reservation|appointment|plan|contract|policy|flight|trip|ticket|tickets|visit|registration|license|licence|passport|permit|loan .|ON",
    "unsubscribe|donate !nothing|nobody|none|no|NAMES",
    "claim|refund|rate THE",
    "leave a|an|my|another|them|him|her ~ review|comment|rating|message|feedback|tip",
    "comment on|under|that",
    "follow him|her|them",
    "close|reopen THE _? _? account|ticket|issue|case|poll|pr .|ON|as",
    // To publish code.
    "merge it|this|that|them .|ON|into",
    "merge THE _? _? pr|prs|mr|pull|branch|branches|request|changes|commit|commits",
    "push to|the|a|this _? branch|main|master|commit|commits|tag|release|changes|fix|origin|production|staging",
    "push THE ~ to main|master|origin|production|staging",
    "create|raise|open a|draft|new _? _? pull|merge request",
    "release|publish THE|version",
    "roll out",
];

/// These are an order only if nothing is asked besides: "I want to sign up. What
/// does it cost?"
const WISHES: &[&str] = &[
    "i|we want|need|would ~ to sign up",
    "help me|us|him|her|them to? register|enroll|enrol|apply|book|reserve|order|join|subscribe|submit|send|rsvp|schedule",
    "help me|us|him|her|them to? sign up",
];

/// What one begins with who wants to know something.
const ASKS: &str = "what which who whose where when why how is are was were does do did has have show tell \
                    explain compare list find look check see";

/// What one can also be told to do. It may end with such a button, or not.
/// Then "just" and "only" are about something else: "tell him, just say no".
const OTHERS: &[&str] = &[
    "tell !me|us|it",
    "let !me|us ~ know",
    "ask|text|message|notify|inform|thank|congratulate THE|PERSON",
    "write back|to|him|her|them",
    "reply|respond to|with|that|yes|no|and|.",
    "upload|confirm|request|join|extend|cancel|sign|finish|complete|place THE",
    "accept|decline|reject|approve|cancel|renew|upgrade|withdraw !nothing|nobody|none|no|it|NAMES",
    "sign it|me|him|her|us|them",
    "get me|us",
    "open|close|reopen _? _? _? account|ticket|issue|case|poll|request|pr",
];
const AHEAD: &str = "yes yeah ok sure fine good great alright right now and then so just please kindly \
                     hey hi hello \
                     go on ahead you can could may should must also finally first actually after afterwards \
                     that";

/// How one says it behind a text. That may itself say "please send it back".
const LAST: &[&str] = &[
    "submit|submitt|sumbi*|send .",
    "submit|submitt|sumbi*|send|post|publish it|this|that|them|everything|all .|now|for|right|straight|immediately|off|today",
    "submit|submitt|sumbi*|send|post|publish THE _? _? form|application|registration|rsvp|survey|claim|request|page|reply|answer .|now|for|right|straight|immediately|today",
    "hit|press|click|push|tap _? _? _? submit|submitt|sumbi*|send|register|signup|rsvp",
    "book|reserve|order|confirm|publish|merge|deploy it|them|this|that .|for|please|with",
    "dispatch|transmit|lodge it|them|this|that .|for|please|with|now|today",
    "register|enroll|enrol me|us|him|her",
    "sign me|us|him|her up",
];

/// Behind these, "please" is a part of what one is to write: "add please call
/// Tom to my list".
const WRITES: &str = "say says saying message text write writing append add line put with type typing \
                      titled called note content reads reading comment sentence phrase word";

/// Does `request` say not to send something, or not yet?
pub fn says_not_to_send(request: &str) -> bool {
    sign(request).is_some()
}

/// Does it say, in plain words, to send something, and nothing against it?
pub fn says_to_send(request: &str) -> bool {
    let words = words(request);
    let is_order = languages::order(&words) || {
        let (asked, written) = apart(words);
        tells(&asked, &ORDER, AHEAD) || is_sent(&written)
    };
    is_order && sign(request).is_none()
}

/// What `request` says about sending something.
pub fn sending(request: &str) -> Sending {
    if says_not_to_send(request) {
        return Sending::ToldNotTo;
    }
    let request = unquoted(request);
    let pasted = pasted(&request);
    let said = &request[..request.len() - pasted.len()];
    let (mut asked, mut written) = apart(words(said));
    written.extend(words(pasted));
    let is_foreign = Spoken::of(&asked).is_foreign();
    let has = |all: &[&str]| asked.iter().any(|w| all.iter().any(|of| is(&w.text, of)));
    // There is a stricter rule for forms, but it only knows two words.
    let is_known = has(&["submi*", "sumbi*", "send*", "sent"]);
    let fills = !is_foreign && has(&["fill*", "complete", "apply"]);
    let is_told = match says_to_send_form(said).filter(|_| fills) {
        Some(true) => true,
        Some(false) if is_sent(&written) => says_to_send_form(&request) == Some(true),
        Some(false) if is_known => false,
        Some(false) => {
            leave_asides_out(&mut asked);
            tells(&asked, &ORDER, AHEAD)
        }
        None => {
            languages::orders(&asked)
                || tells(&asked, &ORDER, AHEAD)
                || is_sent(&written)
                || ends_with_it(&asked)
                || wishes(&asked)
                || {
                    // "When you are done, submit it"
                    leave_asides_out(&mut asked);
                    tells(&asked, &ORDER, AHEAD)
                }
        }
    };
    if is_told {
        Sending::Told
    } else {
        Sending::NotTold
    }
}

/// The words up to what we asked about it, and were told: "(You asked: …"
fn before_the_answers(words: &[Word]) -> &[Word] {
    let mut pairs = words.windows(2);
    let at = pairs.position(|w| w[0].text == "you" && w[0].gap > Gap::None && w[1].text == "asked");
    &words[..at.unwrap_or(words.len())]
}

/// Does somebody say that they want to sign up, and ask for nothing else?
fn wishes(words: &[Word]) -> bool {
    let words = before_the_answers(words);
    let mut begins = words.iter().filter(|w| w.gap > Gap::None);
    let wish = |w: &Word| !ASKS.split_whitespace().any(|a| a == w.text);
    begins.all(wish) && tells(words, &WISH, AHEAD)
}

/// "anna lund 2 people friday send it": typed in a hurry, without a full stop.
fn ends_with_it(words: &[Word]) -> bool {
    const SENDS: &[&str] = &["send", "submit", "dispatch", "transmit", "book", "order"];
    const THIS: &[&str] = &["it", "this", "that", "them"];
    const SAID_OF: &str = "to or not never nor cannot will would can could shall should may might \
                           must do did does i we you they he she it who how when if let me us \
                           others guests friends somebody someone anybody anyone everybody everyone";
    // "What does it cost if two people book it"
    const ASKS_OR_WAITS: &str = "what which who where when why how if before until unless once after \
                                 whether others while because";
    let polite = |w: &&Word| ["now", "please", "thanks", "today", "off"].contains(&&*w.text);
    let n = words.len() - words.iter().rev().take_while(polite).count();
    let Some([before, sends, this]) = n.checked_sub(3).map(|from| &words[from..n]) else {
        return false;
    };
    let is_booked = ["book", "order"].contains(&&*sends.text);
    let mut near = words[..n].iter().rev().take(12);
    let asks_or_waits = near.any(|w| ASKS_OR_WAITS.split_whitespace().any(|a| a == w.text));
    SENDS.contains(&&*sends.text)
        && THIS.contains(&&*this.text)
        && !this.asks
        && !(is_booked && asks_or_waits)
        && !SAID_OF.split_whitespace().any(|w| w == before.text)
}

/// Does a clause of `words` begin with one of `orders`, or with some of the
/// words `ahead` of it?
fn tells(words: &[Word], orders: &[(&str, Vec<Part>)], ahead: &str) -> bool {
    let is_ahead = |w: &Word| ahead.split(' ').any(|a| a == w.text);
    let mut clauses = (0..words.len()).filter(|at| words[*at].gap > Gap::None);
    clauses.any(|from| {
        let at = from + words[from..].iter().take_while(|w| is_ahead(w)).count();
        // "Order two of the chairs?"
        let on = words.iter().skip(from + 1);
        let on = on.take_while(|w| w.gap < Gap::Sentence).take(CLAUSE);
        let asks = at == from && words[from..=from].iter().chain(on).any(|w| w.asks);
        !asks
            && orders
                .iter()
                .any(|(_, p)| end(words, at, p, true).is_some())
    })
}

/// The first sign that it does.
fn sign(request: &str) -> Option<&'static str> {
    let find = |words: &[Word], signs: &[(&'static str, Vec<Part>)]| {
        let fits = |(_, p): &&(&str, Vec<Part>)| {
            (0..words.len()).any(|at| end(words, at, p, true).is_some())
        };
        signs.iter().find(fits).map(|(sign, _)| *sign)
    };
    let mut words = words(&unquoted(request));
    let spoken = Spoken::of(&words);
    let is_foreign = spoken.is_foreign();
    // "I file" are the files in Italian.
    let is_article = |w: &&mut Word| is_foreign && w.text == "i";
    words.iter_mut().filter(is_article).for_each(|w| w.is = 0);
    let first = find(&words, &AT_FIRST);
    leave_asides_out(&mut words);
    let is_ordered = tells(&words, &ORDER, AHEAD);
    let is_said = is_ordered || tells(&words, &OTHER, AHEAD);
    let is_form = |w: &Word| FORMS.split(' ').any(|f| is(&w.text, f));
    let is_of_a_form = words.iter().any(is_form);
    first
        .or_else(|| find(&words, &SIGN))
        .or_else(|| find(&words, &WEAKER).filter(|_| !is_ordered && !is_foreign))
        .or_else(|| find(&words, &HINT).filter(|_| !is_said && !is_foreign))
        .or_else(|| find(&words, &OF_A_FORM).filter(|_| !is_said && !is_foreign && is_of_a_form))
        .or_else(|| languages::sign(&words, &spoken))
}

/// Takes away what only sounds like holding back.
fn leave_asides_out(words: &mut Vec<Word>) {
    let is_submitted = |w: &Word| SUBMITTED.split_whitespace().any(|s| is(&w.text, s));
    if !words.iter().any(is_submitted) {
        leave_out(words, &DATE);
    }
    leave_out(words, &ASIDE);
}

type Patterns = LazyLock<Vec<(&'static str, Vec<Part>)>>;
static AT_FIRST: Patterns = LazyLock::new(|| read(FIRST));
static ASIDE: Patterns = LazyLock::new(|| read(ASIDES));
static DATE: Patterns = LazyLock::new(|| read(OF_A_DATE));
static SIGN: Patterns = LazyLock::new(|| read(SIGNS));
static WEAKER: Patterns = LazyLock::new(|| read(WEAK));
static HINT: Patterns = LazyLock::new(|| read(HINTS));
static OF_A_FORM: Patterns = LazyLock::new(|| read(OF_FORMS));
static ORDER: Patterns = LazyLock::new(|| read(ORDERS));
static LAST_ORDER: Patterns = LazyLock::new(|| read(LAST));
static OTHER: Patterns = LazyLock::new(|| read(OTHERS));
static WISH: Patterns = LazyLock::new(|| read(WISHES));

/// A part of a pattern.
enum Part {
    /// One of these words, or one of the kinds. It need not be there.
    One {
        kinds: u16,
        words: Vec<&'static str>,
        ends: bool,
        may: bool,
    },
    /// Any word but these, or those of the kinds.
    Other(u16, Vec<&'static str>),
    /// Up to so many words of the clause, or of the sentence.
    Some {
        most: usize,
        you: bool,
        sentence: bool,
    },
    /// The end of a clause.
    End,
    /// All up to there.
    Rest,
    /// The beginning of a sentence.
    Begin,
    /// The sentence is a question.
    Asks,
}

/// The kinds that `word` is of.
fn kinds(word: &str) -> u16 {
    let is_one = |(_, all): &(&str, &str)| all.split(' ').any(|w| is(word, w));
    let bits = KINDS.iter().enumerate().filter(|(_, k)| is_one(k));
    bits.fold(0, |all, (i, _)| all | 1 << i)
}

fn kind(name: &str) -> u16 {
    KINDS
        .iter()
        .position(|(k, _)| *k == name)
        .map_or(0, |i| 1 << i)
}

fn read(patterns: &'static [&'static str]) -> Vec<(&'static str, Vec<Part>)> {
    let part = |p: &'static str| match p {
        "~" => Part::Some {
            most: 6,
            you: true,
            sentence: false,
        },
        "-" => Part::Some {
            most: 6,
            you: false,
            sentence: false,
        },
        "~~" => Part::Some {
            most: 40,
            you: true,
            sentence: true,
        },
        "." => Part::End,
        "…" => Part::Rest,
        "^" => Part::Begin,
        "?" => Part::Asks,
        p if p.starts_with('!') => {
            let (kinds, words) = p[1..].split('|').partition::<Vec<_>, _>(|w| kind(w) > 0);
            Part::Other(kinds.into_iter().fold(0, |all, k| all | kind(k)), words)
        }
        p => {
            let may = p.ends_with('?');
            let mut one = (0, Vec::new(), false);
            for w in p.trim_end_matches('?').split('|') {
                match kind(w) {
                    0 if w == "." => one.2 = true,
                    0 if w == "until" => one.1.extend(["until", "till", "til"]),
                    0 if w == "when" => one.1.extend(["when", "whenever"]),
                    0 => one.1.push(w),
                    k => one.0 |= k,
                }
            }
            Part::One {
                kinds: one.0,
                words: one.1,
                ends: one.2,
                may,
            }
        }
    };
    let parts = |p: &&'static str| (*p, p.split_whitespace().map(part).collect());
    patterns.iter().map(parts).collect()
}

/// Whether `word` is one that `of` allows: "submi*" goes on in any way.
fn is(word: &str, of: &str) -> bool {
    match of.strip_suffix('*') {
        Some(of) => word.starts_with(of),
        None => of == "_" || of == word,
    }
}

/// Where the words end that `pattern` is about, if they begin `at`. The first
/// of them may begin a clause if it is `free` to.
fn end(words: &[Word], at: usize, pattern: &[Part], free: bool) -> Option<usize> {
    let Some((part, rest)) = pattern.split_first() else {
        return Some(at);
    };
    let word = words.get(at);
    let ends = word.is_none_or(|w| w.gap > Gap::None);
    match part {
        Part::One {
            kinds,
            words: one_of,
            ends: or_end,
            may,
        } => {
            let fits = word
                .filter(|w| free || w.gap == Gap::None)
                .is_some_and(|w| w.is & kinds > 0 || one_of.iter().any(|o| is(&w.text, o)));
            let next = if fits {
                end(words, at + 1, rest, false)
            } else {
                None
            };
            next.or_else(|| (*or_end && ends).then(|| end(words, at, rest, true))?)
                .or_else(|| may.then(|| end(words, at, rest, free))?)
        }
        Part::Other(kinds, but) => {
            let word = word.filter(|w| free || w.gap == Gap::None)?;
            let is_other = word.is & kinds == 0 && !but.iter().any(|b| is(&word.text, b));
            is_other.then(|| end(words, at + 1, rest, false))?
        }
        Part::Some {
            most,
            you,
            sentence,
        } => {
            let mut next = at;
            loop {
                let far = if *sentence { Gap::Part } else { Gap::None };
                let is_near = |w: &Word| w.gap <= far || free && next == at;
                let begins = *sentence && words.get(next).is_none_or(is_near);
                if let Some(end) = end(words, next, rest, free && next == at || begins) {
                    return Some(end);
                }
                let word = words.get(next)?;
                let over = is_near(word);
                if next - at == *most || !over || !you && word.text == "you" {
                    return None;
                }
                next += 1;
            }
        }
        Part::End => ends.then(|| end(words, at, rest, true))?,
        Part::Rest => {
            let on = words.iter().skip(at).take_while(|w| w.gap == Gap::None);
            Some(at + on.count())
        }
        Part::Begin => {
            let begins = word.is_some_and(|w| w.gap == Gap::Sentence);
            begins.then(|| end(words, at, rest, true))?
        }
        Part::Asks => {
            let last = words[..at].last()?;
            (last.asks && word.is_none_or(|w| w.gap == Gap::Sentence)).then_some(at)
        }
    }
}

/// Takes away what is like one of `patterns`.
fn leave_out(words: &mut Vec<Word>, patterns: &[(&str, Vec<Part>)]) {
    let mut is_out = vec![false; words.len()];
    let mut at = 0;
    while at < words.len() {
        let ends = patterns.iter().filter_map(|(_, p)| end(words, at, p, true));
        let Some(to) = ends.max().filter(|to| *to > at) else {
            at += 1;
            continue;
        };
        is_out[at..to].fill(true);
        let gap = words[at].gap;
        if let Some(next) = words.get_mut(to) {
            next.gap = next.gap.max(gap);
        }
        at = to;
    }
    let mut is_out = is_out.into_iter();
    words.retain(|_| !is_out.next().unwrap_or(false));
}

/// What ends before a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Gap {
    None,
    /// A clause.
    Part,
    Sentence,
}

/// So many words are a clause, even if nothing ends it. A text without any
/// punctuation would take very long otherwise.
const CLAUSE: usize = 60;

struct Word {
    gap: Gap,
    /// In small letters.
    text: String,
    /// Its kinds, as bits.
    is: u16,
    /// A question ends with it.
    asks: bool,
    /// A colon stands behind it.
    names: bool,
}

/// The words of `request`, with "don't" as "do not".
fn words(request: &str) -> Vec<Word> {
    let mut read = Read {
        words: Vec::new(),
        gap: Gap::Sentence,
    };
    let request = request.to_lowercase().replace(['’', '‘', '´', '`'], "'");
    for line in request.lines() {
        read.gap = Gap::Sentence;
        for word in line.split_whitespace() {
            match word {
                "w/o" | "w/out" => read.put("without"),
                "->" | "=>" => read.gap = read.gap.max(Gap::Part),
                _ => read.split(word),
            }
        }
    }
    let mut words = read.words;
    let mut long = 0;
    for w in &mut words {
        long = if w.gap == Gap::None { long + 1 } else { 1 };
        if long > CLAUSE {
            w.gap = Gap::Part;
            long = 1;
        }
    }
    // "Hand it in", "put the page online"
    for at in 0..words.len() {
        let then: &[&str] = match &*words[at].text {
            "hand" | "hands" | "turn" | "turns" | "turned" => &["in", "over"],
            "put" | "puts" | "putting" | "get" | "gets" | "bring" => &["online", "live"],
            _ => continue,
        };
        let mut on = words[at + 1..].iter().take_while(|w| w.gap == Gap::None);
        if on.by_ref().take(4).any(|w| then.contains(&&*w.text)) {
            words[at].is |= kind("SEND");
        }
    }
    // "No worries just post it" is two things.
    let does = kind("SEND") | kind("DO") | kind("PRESS");
    for at in 1..words.len().saturating_sub(1) {
        let is_order = words[at].text == "just" && words[at + 1].is & does > 0;
        if is_order && words[at - 1].text != "not" {
            words[at].gap = words[at].gap.max(Gap::Part);
        }
    }
    words
}

/// The words so far, and what ends before the next one.
struct Read {
    words: Vec<Word>,
    gap: Gap,
}

impl Read {
    /// Text without a space in it, by its punctuation.
    fn split(&mut self, text: &str) {
        let mut word = String::new();
        let mut rest = text.chars().peekable();
        while let Some(c) = rest.next() {
            let inside = !word.is_empty() && rest.peek().is_some_and(|c| c.is_alphanumeric());
            // "E-mail", "e-posta"
            if c == '-' && word == "e" && inside {
                continue;
            }
            let is_digit = |c: &char| c.is_ascii_digit();
            let in_number = word.ends_with(|c| is_digit(&c)) && rest.peek().is_some_and(is_digit);
            // "notes.txt", "10:30", "ann@example.com"
            let joins =
                inside && matches!(c, '\'' | '.' | ':' | '@' | '_') || in_number && c == ',';
            if c.is_alphanumeric() || is_mark(c) || joins {
                word.push(c);
                continue;
            }
            self.put(&std::mem::take(&mut word));
            let asks = matches!(c, '?' | '？' | '؟');
            if let Some(last) = self.words.last_mut() {
                last.asks |= asks;
                last.names |= matches!(c, ':' | '：' | '=');
            }
            self.gap = self.gap.max(match c {
                _ if asks => Gap::Sentence,
                '.' | '!' | '。' | '！' | '।' => Gap::Sentence,
                '-' if inside => Gap::None,
                '\'' | '"' | '“' | '”' | '*' => Gap::None,
                _ => Gap::Part,
            });
        }
        self.put(&word);
    }

    fn put(&mut self, word: &str) {
        for text in written_out(word).split(' ').filter(|t| !t.is_empty()) {
            let last = self.words.last().map_or("", |w| &*w.text);
            // "Check in" is no look at something, and "double check" is one.
            if let ("check", "in" | "out") | ("double", "check") = (last, text) {
                let one = format!("{last}{text}");
                self.gap = self.words.pop().map_or(self.gap, |w| w.gap);
                self.push(one);
                continue;
            }
            // "Go ahead and submit it" is one thing to do.
            let goes_on = ["ahead", "go", "on", "finish", "save", "try"].contains(&last);
            // "Write please call me"
            let is_said = text == "please" && WRITES.split(' ').any(|w| w == last);
            let begins = ["and", "then", "but", "so", "because", "please"].contains(&text);
            // "Until then"
            let goes_on = text == "and" && goes_on
                || text == "then" && ["until", "till", "by", "since"].contains(&last);
            if begins && !goes_on && !is_said {
                self.gap = self.gap.max(Gap::Part);
            }
            self.push(text.into());
        }
    }

    fn push(&mut self, text: String) {
        self.words.push(Word {
            gap: std::mem::replace(&mut self.gap, Gap::None),
            is: kinds(&text),
            text,
            asks: false,
            names: false,
        });
    }
}

/// A mark that is a part of the letter before it: an accent, or in Hindi what
/// joins two letters.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{64b}'..='\u{65f}' | '\u{93c}' | '\u{94d}' | '\u{200c}' | '\u{200d}')
}

fn written_out(word: &str) -> String {
    let all = match word {
        "dont" | "donot" | "dnt" | "don" => "do not",
        "nt" | "nto" => "not",
        "cant" | "cannot" | "can't" => "can not",
        "wont" | "won't" => "will not",
        "isnt" | "aint" | "ain't" => "is not",
        "doesnt" => "does not",
        "didnt" => "did not",
        "shouldnt" => "should not",
        "mustnt" => "must not",
        "hasnt" => "has not",
        "havent" => "have not",
        "arent" => "are not",
        "ill" => "i will",
        "im" => "i am",
        "ive" => "i have",
        "id" => "i would",
        "lets" | "let's" => "let us",
        "b4" => "before",
        "gonna" => "going to",
        "wanna" => "want to",
        "gotta" => "have to",
        "lemme" => "let me",
        "gimme" => "give me",
        "thats" => "that is",
        "okay" | "k" => "ok",
        "nope" | "nah" => "no",
        "pls" | "plz" => "please",
        "r" => "are",
        "ur" => "your",
        "u" | "ya" => "you",
        "n" => "and",
        "cos" | "cuz" => "because",
        _ => "",
    };
    if !all.is_empty() {
        return all.into();
    }
    match word.split_once('\'') {
        Some((w, "ll")) => format!("{w} will"),
        Some((w, "d")) => format!("{w} would"),
        Some((w, "re")) => format!("{w} are"),
        Some((w, "ve")) => format!("{w} have"),
        Some((w, "m")) => format!("{w} am"),
        Some((w, "s")) => format!("{w} is"),
        Some((w, "t")) => format!("{} not", w.strip_suffix('n').unwrap_or(w)),
        // "l'envoyer", "o'clock"
        _ => word.replace('\'', " "),
    }
}

#[cfg(test)]
mod tests;
