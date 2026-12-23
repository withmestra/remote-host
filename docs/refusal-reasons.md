# Refusal reasons

A host that refuses a login sends `LoginResponse.error` as `Access refused: <reason>`. A host from before reasons sent `Access refused` and
nothing more, and a viewer that does not know the reason still sees `refused` in the text, so each side works with the other.

| Reason | Meaning |
| --- | --- |
| `used` | The ticket was valid and has been used already (each opens one session). |
| `expired` | The ticket's time is over. |
| `clock` | The ticket is not valid yet: this PC's clock is behind, or the link was made ahead of time. |
| `screen` | The ticket, or the id dialled, is for another screen. |
| `invalid` | Not a ticket this host accepts (shape, signature, kind, a stock password, an unsecured stream). Never said more precisely: a stranger learns nothing. |
| `hold` | The screen is on hold (Mestra's kill switch), has no record yet, or is waiting out a lost record. |
| `busy` | Too many tickets are waiting to be used on this screen. On Linux, also: another session is controlling it. |
| `nouser` | Nobody is signed in at the PC (the console session shows the sign-in screen), so there is no desktop to show and no Player. |
| `noplayer` | Someone is signed in but the Mestra Player has not answered for a few seconds, so a session could not be ended or watched. |
| `nonotice` | The on-screen notice the session needs could not be shown. |
| `ended` | The session was ended while it was starting. |

The words come from `mestra_host::login::why`; add one there, here, and in the viewer's table together. Only the reasons after the ticket's
signature has passed (`used`, `expired`, `clock`, `screen`, `busy`) say something about a real ticket; a login with anything else wrong says
`invalid`. `hold`, `nouser`, `noplayer` and `nonotice` describe the PC, not the ticket.
