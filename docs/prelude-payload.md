# What homegate and the Pubky app send to Prelude

Prelude is the provider that sends the SMS code during phone verification. This note lists every piece of data that reaches Prelude, says which of it Prelude needs to deliver the code, and which is sent only to help Prelude detect fraud. It is meant as the source for the Privacy Policy disclosure.

## Summary

- Prelude needs one thing to send a code: the phone number.
- We currently send three more things, all optional and all for fraud detection: the user's IP address, the browser's User-Agent, and a reference to browser signals that Prelude's own script collects in the user's browser.
- Homegate passes the IP address, User-Agent and dispatch ID on to Prelude and does not store or log them itself.
- We never send Prelude the user's public key, their signup code, or anything else that identifies their Pubky account.
- Homegate keeps no raw phone number, and its database keeps nothing that points to Prelude's records once a verification is over.

## Data sent to Prelude

### 1. When the user asks for a code

Homegate calls Prelude's "create verification" endpoint (`POST /v2/verification`) with:

| Data | Prelude field | Required by Prelude | Purpose | Sent when |
|---|---|---|---|---|
| Phone number, in full international format | `target.value` | Yes | Delivering the SMS | Always |
| IP address of the user's device | `signals.ip` | No | Fraud detection | Whenever homegate can determine it, which in production is the normal case |
| User-Agent header of the user's browser or app | `signals.user_agent` | No | Fraud detection. Prelude derives platform, device model and OS version from it | Whenever the request carries one |
| Dispatch ID | `dispatch_id` | No | Fraud detection. Refers to the browser signals described in section 3 | Only when the app supplied one |

Prelude's API reference marks only `target` as required. It describes `signals` as "the signals used for anti-fraud".

### 2. When the user enters the code

Homegate calls Prelude's "check" endpoint (`POST /v2/verification/check`) with the phone number and the code the user typed. Both are required. Nothing else is sent.

### 3. Browser signals collected by Prelude's script

Before asking homegate for a code, the Pubky web app runs Prelude's script (`dispatchSignals` from `@prelude.so/js-sdk`) in the user's browser. The script collects information about the browser and reports it to Prelude under our Prelude account. It returns a dispatch ID, which the app passes to homegate, and homegate passes to Prelude with the phone number (the last row of the table above). This is how Prelude connects the browser signals to the phone number.

Two points for the disclosure:

- This data does not pass through homegate. Homegate sees only the dispatch ID, never the signals.
- Prelude's public documentation does not list which browser attributes the script collects. It says only that the script "adds browser information to the verification, which Prelude uses to detect fraud". An exact list has to come from Prelude.

The script runs only when a Prelude SDK key is configured for the app, which it is in production. If the script fails or takes too long, the app continues without a dispatch ID.

## What Prelude returns, and what homegate keeps

Prelude answers with an ID for the verification, a status (sent, retry, blocked) and, if blocked, a reason. Homegate stores:

- A hash of the phone number, made with a secret key, never the number itself. It is kept for 365 days after a successful verification, because the yearly limit on verifications per number needs it, and for 7 days otherwise.
- Prelude's verification ID, only while the verification is open. It is erased as soon as the verification succeeds or fails. A verification the user abandons is deleted, ID included, after 7 days.
- Not the signup code. Homegate hands the code to the user and does not record it, so nothing in homegate's database connects a phone number hash to a Pubky account.

Homegate's logs contain Prelude's verification ID for some events (a blocked number, a repeated request). No log line written while handling a verification contains the phone number. One exception remains: at startup homegate logs the phone numbers an operator has configured as exempt from the limits (test numbers, not users').

## What Prelude says about leaving the optional data out

A verification works with the phone number alone. The optional data affects only how well Prelude can tell a real user from an automated one. Prelude's fraud-prevention guide recommends sending signals and gives its own estimate of how much each improves detection: IP address 50%, device ID 40%, platform 35%, down to app version 10%. The User-Agent is not in that list by itself; Prelude uses it to work out platform, device model and OS version when those are not sent separately.

The fraud in question is mostly "SMS pumping": automated requests for codes to numbers the attacker earns money from. We pay for every SMS, so weaker detection has a direct cost.

## Minimum payload

The strict minimum is the phone number (and, on the second call, the code). Everything else can be removed without breaking verification:

| Data | Effect of removing it |
|---|---|
| Browser signals and dispatch ID | Prelude's script no longer runs in the user's browser. Prelude loses its browser-based fraud signal. Needs a change in the Pubky app and in homegate. |
| User-Agent | Prelude can no longer infer platform, device model and OS version. Needs a change in homegate only. |
| IP address | Prelude loses the signal it rates highest. Needs a change in homegate only. |

We keep sending all of them, because we rely on Prelude's fraud detection. Homegate only passes them on. It does not write the IP address, the User-Agent or the dispatch ID to its database or to its logs.

## Not covered here

- Logs outside homegate. The reverse proxy in front of homegate has its own access logs, which typically record IP address and User-Agent. Their content and retention are an operations matter.
- How long Prelude keeps the data. Its public documentation gives no retention period. It does offer an API to delete one end user's personal data.
- Data Prelude sees by itself, such as the IP address of the browser when its script reports signals.

## Sources

- Homegate: `src/sms_verification/prelude_api.rs` (the two requests), `src/sms_verification/http.rs` (where IP address and User-Agent come from), `src/shared/data_retention.rs` (retention).
- Pubky app: `src/core/services/homegate/homegate.ts`.
- Prelude: [create or retry a verification](https://docs.prelude.so/verify/v2/api-reference/create-or-retry-a-verification), [prevent fraud](https://docs.prelude.so/verify/v2/documentation/prevent-fraud), [web SDK](https://docs.prelude.so/introduction/frontend-sdks/web).
