<!-- Converted to Markdown by fsfast from https://www.w3.org/TR/trace-context-2/ (retrieved 2026-12-17). Copyright World Wide Web Consortium; distributed under the W3C Software and Document License: https://www.w3.org/copyright/software-license-2023/ (formerly https://www.w3.org/Consortium/Legal/2015/copyright-software-and-document). -->

<div class="head">

<a href="https://www.w3.org/" class="logo"><img src="https://www.w3.org/StyleSheets/TR/2021/logos/W3C" crossorigin="" width="72" height="48" alt="W3C" /></a>

# Trace Context Level 2

[W3C Candidate Recommendation Draft](https://www.w3.org/standards/types#CRD) 28 March 2024

More details about this document

This version:  
<a href="https://www.w3.org/TR/2024/CRD-trace-context-2-20240328/" class="u-url">https://www.w3.org/TR/2024/CRD-trace-context-2-20240328/</a>

Latest published version:  
<https://www.w3.org/TR/trace-context-2/>

Latest editor's draft:  
<https://w3c.github.io/trace-context/>

History:  
<https://www.w3.org/standards/history/trace-context-2/>

[Commit history](https://github.com/w3c/trace-context/commits/main)

Implementation report:  
<https://w3c.github.io/trace-context/implementations>

Editors:  
<span class="p-name fn">Sergey Kanzhelev</span> (<a href="https://google.com" class="p-org org h-org">Google</a>)

<span class="p-name fn">Daniel Dyla</span> (<a href="https://dynatrace.com" class="p-org org h-org">Dynatrace</a>)

<span class="p-name fn">Yuri Shkuro</span> (<span class="p-org org h-org">Meta</span>)

<span class="p-name fn">J. Kalyana Sundaram</span> (<span class="p-org org h-org">Microsoft</span>)

<span class="p-name fn">Bastian Krol</span> (<span class="p-org org h-org">IBM</span>)

Former editors:  
<span class="p-name fn">Nik Molnar</span>

<span class="p-name fn">Alois Reitbauer</span>

<span class="p-name fn">Morgan McLean</span>

<span class="p-name fn">Bogdan Drutu</span>

<span class="p-name fn">Daniel Khan</span>

Feedback:  
[GitHub w3c/trace-context](https://github.com/w3c/trace-context/) ([pull requests](https://github.com/w3c/trace-context/pulls/), [new issue](https://github.com/w3c/trace-context/issues/new/choose), [open issues](https://github.com/w3c/trace-context/issues/))

[public-trace-context@w3.org](mailto:public-trace-context@w3.org?subject=trace-context) with subject line <span class="kbd">trace-context</span> (<a href="https://lists.w3.org/Archives/Public/public-trace-context" rel="discussion">archives</a>)

Discussions  
[We are on Slack.](https://w3cdistributedtracing.slack.com/)

[Copyright](https://www.w3.org/policies/#copyright) © 2024 [World Wide Web Consortium](https://www.w3.org/). W3C<sup>®</sup> [liability](https://www.w3.org/policies/#Legal_Disclaimer), [trademark](https://www.w3.org/policies/#W3C_Trademarks) and <a href="https://www.w3.org/copyright/software-license-2023/" rel="license" title="W3C Software and Document Notice and License">permissive document license</a> rules apply.

------------------------------------------------------------------------

</div>

<div id="abstract" class="section introductory">

## Abstract

This specification defines standard HTTP headers and a value format to propagate context information that enables distributed tracing scenarios. The specification standardizes how context information is sent and modified between services. Context information uniquely identifies individual requests in a distributed system and also defines a means to add and propagate provider-specific context information.

</div>

<div id="sotd" class="section introductory">

## Status of This Document

*This section describes the status of this document at the time of its publication. A list of current W3C publications and the latest revision of this technical report can be found in the [W3C technical reports index](https://www.w3.org/TR/) at https://www.w3.org/TR/.*

This new version adds considerations for the generation of the `trace-id` and `span-id` fields, and adds the random trace ID flag.

As an exit criteria, the Working Group intends to demonstrate at least 2 implementations adopting this specification and making use of it, using a test suite.

This document was published by the [Distributed Tracing Working Group](https://www.w3.org/groups/wg/distributed-tracing) as a Candidate Recommendation Draft using the [Recommendation track](https://www.w3.org/2023/Process-20231103/#recs-and-notes).

Publication as a Candidate Recommendation does not imply endorsement by W3C and its Members. A Candidate Recommendation Draft integrates changes from the previous Candidate Recommendation that the Working Group intends to include in a subsequent Candidate Recommendation Snapshot.

This is a draft document and may be updated, replaced or obsoleted by other documents at any time. It is inappropriate to cite this document as other than work in progress.

This document was produced by a group operating under the [W3C Patent Policy](https://www.w3.org/Consortium/Patent-Policy/). W3C maintains a <a href="https://www.w3.org/groups/wg/distributed-tracing/ipr" rel="disclosure">public list of any patent disclosures</a> made in connection with the deliverables of the group; that page also includes instructions for disclosing a patent. An individual who has actual knowledge of a patent which the individual believes contains [Essential Claim(s)](https://www.w3.org/Consortium/Patent-Policy/#def-essential) must disclose the information in accordance with [section 6 of the W3C Patent Policy](https://www.w3.org/Consortium/Patent-Policy/#sec-Disclosure).

This document is governed by the <a href="https://www.w3.org/2023/Process-20231103/" id="w3c_process_revision">03 November 2023 W3C Process Document</a>.

</div>

## Table of Contents

1.  <a href="#abstract" class="tocxref">Abstract</a>
2.  <a href="#sotd" class="tocxref">Status of This Document</a>
3.  <a href="#conformance" class="tocxref">1. Conformance</a>
4.  <a href="#overview" class="tocxref">2. Overview</a>
    1.  <a href="#problem-statement" class="tocxref">2.1 Problem Statement</a>
    2.  <a href="#solution" class="tocxref">2.2 Solution</a>
    3.  <a href="#design-overview" class="tocxref">2.3 Design Overview</a>
5.  <a href="#trace-context-http-request-headers-format" class="tocxref">3. Trace Context HTTP Request Headers Format</a>
    1.  <a href="#relationship-between-the-headers" class="tocxref">3.1 Relationship Between the Headers</a>
    2.  <a href="#traceparent-header" class="tocxref">3.2 Traceparent Header</a>
        1.  <a href="#header-name" class="tocxref">3.2.1 Header Name</a>
        2.  <a href="#traceparent-header-field-values" class="tocxref">3.2.2 traceparent Header Field Values</a>
            1.  <a href="#version" class="tocxref">3.2.2.1 version</a>
            2.  <a href="#version-format" class="tocxref">3.2.2.2 version-format</a>
            3.  <a href="#trace-id" class="tocxref">3.2.2.3 trace-id</a>
            4.  <a href="#parent-id" class="tocxref">3.2.2.4 parent-id</a>
            5.  <a href="#trace-flags" class="tocxref">3.2.2.5 trace-flags</a>
                1.  <a href="#sampled-flag" class="tocxref">3.2.2.5.1 Sampled flag</a>
                2.  <a href="#random-trace-id-flag" class="tocxref">3.2.2.5.2 Random Trace ID Flag</a>
                3.  <a href="#other-flags" class="tocxref">3.2.2.5.3 Other Flags</a>
        3.  <a href="#examples-of-http-traceparent-headers" class="tocxref">3.2.3 Examples of HTTP traceparent Headers</a>
        4.  <a href="#versioning-of-traceparent" class="tocxref">3.2.4 Versioning of traceparent</a>
    3.  <a href="#tracestate-header" class="tocxref">3.3 Tracestate Header</a>
        1.  <a href="#header-name-0" class="tocxref">3.3.1 Header Name</a>
        2.  <a href="#tracestate-header-field-values" class="tocxref">3.3.2 tracestate Header Field Values</a>
            1.  <a href="#list" class="tocxref">3.3.2.1 list</a>
            2.  <a href="#list-members" class="tocxref">3.3.2.2 list-members</a>
                1.  <a href="#key" class="tocxref">3.3.2.2.1 Key</a>
                2.  <a href="#value" class="tocxref">3.3.2.2.2 Value</a>
        3.  <a href="#combined-header-value" class="tocxref">3.3.3 Combined Header Value</a>
            1.  <a href="#tracestate-limits" class="tocxref">3.3.3.1 tracestate Limits:</a>
        4.  <a href="#examples-of-tracestate-http-headers" class="tocxref">3.3.4 Examples of tracestate HTTP Headers</a>
        5.  <a href="#versioning-of-tracestate" class="tocxref">3.3.5 Versioning of tracestate</a>
    4.  <a href="#mutating-the-traceparent-field" class="tocxref">3.4 Mutating the traceparent Field</a>
    5.  <a href="#mutating-the-tracestate-field" class="tocxref">3.5 Mutating the tracestate Field</a>
6.  <a href="#processing-model" class="tocxref">4. Processing Model</a>
    1.  <a href="#processing-model-for-working-with-trace-context-request-header" class="tocxref">4.1 Processing Model for Working with Trace Context Request Header</a>
        1.  <a href="#no-traceparent-received" class="tocxref">4.1.1 No traceparent Received</a>
        2.  <a href="#a-traceparent-is-received" class="tocxref">4.1.2 A traceparent is Received</a>
        3.  <a href="#alternative-processing" class="tocxref">4.1.3 Alternative Processing</a>
7.  <a href="#other-communication-protocols" class="tocxref">5. Other Communication Protocols</a>
8.  <a href="#privacy-considerations" class="tocxref">6. Privacy Considerations</a>
    1.  <a href="#privacy-of-traceparent-field" class="tocxref">6.1 Privacy of traceparent field</a>
    2.  <a href="#privacy-of-tracestate-field" class="tocxref">6.2 Privacy of tracestate field</a>
    3.  <a href="#other-risks" class="tocxref">6.3 Other risks</a>
9.  <a href="#security-considerations" class="tocxref">7. Security Considerations</a>
    1.  <a href="#information-exposure" class="tocxref">7.1 Information Exposure</a>
    2.  <a href="#denial-of-service" class="tocxref">7.2 Denial of Service</a>
    3.  <a href="#other-risks-0" class="tocxref">7.3 Other Risks</a>
10. <a href="#considerations-for-trace-id-field-generation" class="tocxref">8. Considerations for trace-id field generation</a>
    1.  <a href="#uniqueness-of-trace-id" class="tocxref">8.1 Uniqueness of <code>trace-id</code></a>
    2.  <a href="#randomness-of-trace-id" class="tocxref">8.2 Randomness of <code>trace-id</code></a>
    3.  <a href="#handling-trace-id-for-compliant-platforms-with-shorter-internal-identifiers" class="tocxref">8.3 Handling <code>trace-id</code> for compliant platforms with shorter internal identifiers</a>
    4.  <a href="#interoperating-with-existing-systems-which-use-shorter-identifiers" class="tocxref">8.4 Interoperating with existing systems which use shorter identifiers</a>
11. <a href="#considerations-for-span-id-field-generation" class="tocxref">9. Considerations for <code>span-id</code> field generation</a>
    1.  <a href="#uniqueness-of-span-id" class="tocxref">9.1 Uniqueness of <code>span-id</code></a>
    2.  <a href="#randomness-of-span-id" class="tocxref">9.2 Randomness of <code>span-id</code></a>
12. <a href="#acknowledgments" class="tocxref">A. Acknowledgments</a>
13. <a href="#glossary" class="tocxref">B. Glossary</a>
14. <a href="#references" class="tocxref">C. References</a>
    1.  <a href="#normative-references" class="tocxref">C.1 Normative references</a>

<div id="conformance" class="section">

<div class="header-wrapper">

## 1. Conformance

<a href="#conformance" class="self-link" aria-label="Permalink for Section 1."></a>

</div>

As well as sections marked as non-normative, all authoring guidelines, diagrams, examples, and notes in this specification are non-normative. Everything else in this specification is normative.

The key words *MAY*, *MUST*, *MUST NOT*, *SHOULD*, and *SHOULD NOT* in this document are to be interpreted as described in [BCP 14](https://datatracker.ietf.org/doc/html/bcp14) \[<a href="#bib-rfc2119" class="bibref" data-link-type="biblio" title="Key words for use in RFCs to Indicate Requirement Levels">RFC2119</a>\] \[<a href="#bib-rfc8174" class="bibref" data-link-type="biblio" title="Ambiguity of Uppercase vs Lowercase in RFC 2119 Key Words">RFC8174</a>\] when, and only when, they appear in all capitals, as shown here.

</div>

<div id="overview" class="section">

<div class="header-wrapper">

## 2. Overview

<a href="#overview" class="self-link" aria-label="Permalink for Section 2."></a>

</div>

<div id="problem-statement" class="section">

<div class="header-wrapper">

### 2.1 Problem Statement

<a href="#problem-statement" class="self-link" aria-label="Permalink for Section 2.1"></a>

</div>

Distributed tracing is a methodology implemented by tracing tools to follow, analyze and debug a transaction across multiple software components. Typically, a <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-1" class="internalDFN" data-link-type="dfn">distributed trace</a> traverses more than one component which requires it to be uniquely identifiable across all participating systems. Trace context propagation passes along this unique identification. Today, trace context propagation is implemented individually by each tracing vendor. In multi-vendor environments, this causes interoperability problems, like:

- Traces that are collected by different tracing vendors cannot be correlated as there is no shared unique identifier.
- Traces that cross boundaries between different tracing vendors can not be propagated as there is no uniformly agreed set of identification that is forwarded.
- Vendor specific metadata might be dropped by intermediaries.
- Cloud platform vendors, intermediaries and service providers, cannot guarantee to support trace context propagation as there is no standard to follow.

In the past, these problems did not have a significant impact as most applications were monitored by a single tracing vendor and stayed within the boundaries of a single platform provider. Today, an increasing number of applications are highly distributed and leverage multiple middleware services and cloud platforms.

This transformation of modern applications calls for a distributed tracing context propagation standard.

</div>

<div id="solution" class="section">

<div class="header-wrapper">

### 2.2 Solution

<a href="#solution" class="self-link" aria-label="Permalink for Section 2.2"></a>

</div>

The trace context specification defines a universally agreed-upon format for the exchange of trace context propagation data - referred to as *trace context*. Trace context solves the problems described above by

- providing a unique identifier for individual traces and requests, allowing trace data of multiple providers to be linked together.
- providing an agreed-upon mechanism to forward vendor-specific trace data and avoid broken traces when multiple tracing tools participate in a single transaction.
- providing an industry standard that intermediaries, platforms, and hardware providers can support.

A unified approach for propagating trace data improves visibility into the behavior of distributed applications, facilitating problem and performance analysis. The interoperability provided by trace context is a prerequisite to manage modern micro-service based applications.

The current version of the Trace Context specification is targeted for implementations by applications and services, including web applications running within a browser. Web Browsers or User Agents are not currently in scope as a target implementation.

</div>

<div id="design-overview" class="section">

<div class="header-wrapper">

### 2.3 Design Overview

<a href="#design-overview" class="self-link" aria-label="Permalink for Section 2.3"></a>

</div>

Trace context is split into two individual propagation fields supporting interoperability and vendor-specific extensibility:

- `traceparent` describes the position of the incoming request in its trace graph in a portable, fixed-length format. Its design focuses on fast parsing. Every tracing tool *MUST* properly set `traceparent` even when it only relies on vendor-specific information in `tracestate`
- `tracestate` extends `traceparent` with vendor-specific data represented by a set of name/value pairs. Storing information in `tracestate` is optional.

Tracing tools can provide two levels of compliant behavior interacting with trace context:

- At a minimum they *MUST* propagate the `traceparent` and `tracestate` headers and guarantee traces are not broken. This behavior is also referred to as forwarding a trace.
- In addition they *MAY* also choose to participate in a trace by modifying the `traceparent` header and relevant parts of the `tracestate` header containing their proprietary information. This is also referred to as participating in a trace.

A tracing tool can choose to change this behavior for each individual request to a component it is monitoring.

</div>

</div>

<div id="trace-context-http-request-headers-format" class="section">

<div class="header-wrapper">

## 3. Trace Context HTTP Request Headers Format

<a href="#trace-context-http-request-headers-format" class="self-link" aria-label="Permalink for Section 3."></a>

</div>

This section describes the binding of the <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-2">distributed trace</a> context to `traceparent` and `tracestate` HTTP headers.

<div id="relationship-between-the-headers" class="section">

<div class="header-wrapper">

### 3.1 Relationship Between the Headers

<a href="#relationship-between-the-headers" class="self-link" aria-label="Permalink for Section 3.1"></a>

</div>

The `traceparent` request header represents the incoming request in a tracing system in a common format, understood by all vendors. Here’s an example of a `traceparent` header.

``` http
traceparent: 00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01
```

The `tracestate` request header includes the parent in a potentially vendor-specific format:

``` http
tracestate: congo=t61rcWkgMzE
```

For example, say a client and server in a system use different tracing vendors: Congo and Rojo. A client traced in the Congo system adds the following headers to an outbound HTTP request.

``` http
traceparent: 00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01
tracestate: congo=t61rcWkgMzE
```

**Note**: In this case, the `tracestate` value `t61rcWkgMzE` is the result of Base64 encoding the parent ID (`b7ad6b7169203331`), though such manipulations are not required.

The receiving server, traced in the Rojo tracing system, carries over the `tracestate` it received and adds a new entry to the left.

``` http
traceparent: 00-0af7651916cd43dd8448eb211c80319c-00f067aa0ba902b7-01
tracestate: rojo=00f067aa0ba902b7,congo=t61rcWkgMzE
```

You'll notice that the Rojo system reuses the value of its `traceparent` for its entry in `tracestate`. This means it is a generic tracing system (no proprietary information is being passed). Otherwise, `tracestate` entries are <a href="#dfn-opaque" id="ref-for-dfn-opaque-1" class="internalDFN" data-link-type="dfn|abstract-op">opaque</a> and can be vendor-specific.

If the next receiving server uses Congo, it carries over the `tracestate` from Rojo and adds a new entry for the parent to the left of the previous entry.

``` http
traceparent: 00-0af7651916cd43dd8448eb211c80319c-b9c7c989f97918e1-01
tracestate: congo=ucfJifl5GOE,rojo=00f067aa0ba902b7
```

**Note:** `ucfJifl5GOE` is the Base64 encoded parent ID `b9c7c989f97918e1`.

Notice when Congo wrote its `traceparent` entry, it is not encoded, which helps in consistency for those doing correlation. However, the value of its entry `tracestate` is encoded and different from `traceparent`. This is ok.

Finally, you'll see `tracestate` retains an entry for Rojo exactly as it was, except pushed to the right. The left-most position lets the next server know which tracing system corresponds with `traceparent`. In this case, since Congo wrote `traceparent`, its `tracestate` entry should be left-most.

</div>

<div id="traceparent-header" class="section">

<div class="header-wrapper">

### 3.2 Traceparent Header

<a href="#traceparent-header" class="self-link" aria-label="Permalink for Section 3.2"></a>

</div>

The `traceparent` HTTP header field identifies the incoming request in a tracing system. It has four fields:

- `version`
- `trace-id`
- `parent-id`
- `trace-flags`

<div id="header-name" class="section">

<div class="header-wrapper">

#### 3.2.1 Header Name

<a href="#header-name" class="self-link" aria-label="Permalink for Section 3.2.1"></a>

</div>

Header name: `traceparent`

The header name is [ASCII case-insensitive](https://infra.spec.whatwg.org/#ascii-case-insensitive). That is, `TRACEPARENT`, `TraceParent`, and `traceparent` are considered the same header. The header name is a single word; it does not contain any delimiters such as a hyphen.

In order to increase interoperability across multiple protocols and encourage successful integration, tracing systems *SHOULD* encode the header name as [ASCII lowercase](https://infra.spec.whatwg.org/#ascii-lowercase).

</div>

<div id="traceparent-header-field-values" class="section">

<div class="header-wrapper">

#### 3.2.2 traceparent Header Field Values

<a href="#traceparent-header-field-values" class="self-link" aria-label="Permalink for Section 3.2.2"></a>

</div>

This section uses the Augmented Backus-Naur Form (ABNF) notation of \[<a href="#bib-rfc5234" class="bibref" data-link-type="biblio" title="Augmented BNF for Syntax Specifications: ABNF">RFC5234</a>\], including the DIGIT rule from that document. The `DIGIT` rule defines a single number character `0`-`9`.

``` abnf
HEXDIGLC = DIGIT / "a" / "b" / "c" / "d" / "e" / "f" ; lowercase hex character
value           = version "-" version-format
```

The dash (`-`) character is used as a delimiter between fields.

<div id="version" class="section">

<div class="header-wrapper">

##### 3.2.2.1 version

<a href="#version" class="self-link" aria-label="Permalink for Section 3.2.2.1"></a>

</div>

``` abnf
version         = 2HEXDIGLC   ; this document assumes version 00. Version ff is forbidden
```

Version (`version`) is an 8-bit unsigned integer value, serialized as an ASCII string with two characters. Version 255 (`"ff"`) is invalid. This document specifies version 0 (`"00"`) of the `traceparent` header.

</div>

<div id="version-format" class="section">

<div class="header-wrapper">

##### 3.2.2.2 version-format

<a href="#version-format" class="self-link" aria-label="Permalink for Section 3.2.2.2"></a>

</div>

The following `version-format` definition is used for version `00`.

``` abnf
version-format   = trace-id "-" parent-id "-" trace-flags
trace-id         = 32HEXDIGLC  ; 16 bytes array identifier. All zeroes forbidden
parent-id        = 16HEXDIGLC  ; 8 bytes array identifier. All zeroes forbidden
trace-flags      = 2HEXDIGLC   ; 8 bit flags.
```

</div>

<div id="trace-id" class="section">

<div class="header-wrapper">

##### 3.2.2.3 trace-id

<a href="#trace-id" class="self-link" aria-label="Permalink for Section 3.2.2.3"></a>

</div>

This is the ID of the whole trace forest and is used to uniquely identify a <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-3">distributed trace</a> through a system. It is represented as a 16-byte array, for example, `4bf92f3577b34da6a3ce929d0e0e4736`. All bytes as zero (`00000000000000000000000000000000`) is considered an invalid value.

The value of `trace-id` *SHOULD* be globally unique. One recommended method to ensure global uniqueness, as well as to address some privacy and security considerations, to a satisfactory degree of certainty is to randomly (or pseudo-randomly) generate the `trace-id`. Implementers *SHOULD* use a `trace-id` generation method which randomly (or pseudo-randomly) generates at least the right-most 7 bytes of the ID. If the right-most 7 bytes are randomly (or pseudo-randomly) generated, the corresponding [random trace id flag](#random-trace-id-flag) *SHOULD* be set. For more details, see [considerations for trace-id field generation](#considerations-for-trace-id-field-generation).

If the `trace-id` value is invalid (for example if it contains non-allowed characters or all zeros), vendors *MUST* ignore the `traceparent`.

</div>

<div id="parent-id" class="section">

<div class="header-wrapper">

##### 3.2.2.4 parent-id

<a href="#parent-id" class="self-link" aria-label="Permalink for Section 3.2.2.4"></a>

</div>

This is the ID of this request as known by the caller (in some tracing systems, this is known as the `span-id`, where a `span` is the execution of a client request). It is represented as an 8-byte array, for example, `00f067aa0ba902b7`. All bytes as zero (`0000000000000000`) is considered an invalid value.

Vendors *MUST* ignore the `traceparent` when the `parent-id` is invalid (for example, if it contains non-lowercase hex characters).

</div>

<div id="trace-flags" class="section">

<div class="header-wrapper">

##### 3.2.2.5 trace-flags

<a href="#trace-flags" class="self-link" aria-label="Permalink for Section 3.2.2.5"></a>

</div>

This is an [8-bit field](https://en.wikipedia.org/wiki/Bit_field#firstHeading) that controls tracing flags such as sampling, trace level, etc. These flags are recommendations given by the caller rather than strict rules to follow for three reasons:

1.  An untrusted caller may be able to abuse a tracing system by setting these flags maliciously.
2.  A caller may have a bug which causes the tracing system to have a problem.
3.  Different load between caller service and callee service might force callee to downsample.

You can find more in the section [Security considerations](#security-considerations) of this specification.

Like other fields, `trace-flags` is hex-encoded. For example, all `8` flags set would be `ff` and no flags set would be `00`.

As this is a bit field, the flags cannot be interpreted by a simple equality comparison. For example, both `01` (`00000001`) and `03` (`00000011`) represent that the trace has been sampled because the sampled flag (`00000001`) is set, and `03` and `02` (`00000010`) both represent that at least the right-most 7 bytes of the `trace-id` are randomly (or pseudo-randomly) generated because the random bit (`00000010`) is set. A common mistake when interpreting bit-fields is using a comparison of the whole number rather than interpreting a single bit.

Here is an example of properly handling trace flags:

``` java
static final byte FLAG_SAMPLED = 1; // 00000001
static final byte FLAG_RANDOM = 2; // 00000010
...
boolean sampled = (traceFlags & FLAG_SAMPLED) == FLAG_SAMPLED;
boolean random = (traceFlags & FLAG_RANDOM) == FLAG_RANDOM;
```

<div id="sampled-flag" class="section">

<div class="header-wrapper">

###### 3.2.2.5.1 Sampled flag

<a href="#sampled-flag" class="self-link" aria-label="Permalink for Section 3.2.2.5.1"></a>

</div>

When set, the least significant bit (right-most), denotes that the caller may have recorded trace data. When unset, the caller did not record trace data out-of-band.

There are a number of recording scenarios that may break distributed tracing:

- Only recording a subset of requests results in broken traces.
- Recording information about all incoming and outgoing requests becomes prohibitively expensive, at load.
- Making random or component-specific data collection decisions leads to fragmented data in all traces.

Because of these issues, tracing vendors make their own recording decisions, and there is no consensus on what is the best algorithm for this job.

Various techniques include:

- Probability sampling (sample 1 out of 100 <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-4" class="internalDFN" data-link-type="dfn">distributed traces</a> by flipping a coin)
- Delayed decision (make collection decision based on duration or a result of a request)
- Deferred sampling (let the callee decide whether information about this request needs to be collected)

How these techniques are implemented can be tracing vendor-specific or application-defined.

The `tracestate` field is designed to handle the variety of techniques for making recording decisions (or other specific information) specific for a given vendor. The `sampled` flag provides better interoperability between vendors. It allows vendors to communicate recording decisions and enable a better experience for the customer.

For example, when a SaaS service participates in a <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-5" class="internalDFN" data-link-type="dfn">distributed trace</a>, this service has no knowledge of the tracing vendor used by its caller. This service may produce records of incoming requests for monitoring or troubleshooting purposes. The `sampled` flag can be used to ensure that information about requests that were marked for recording by the caller will also be recorded by SaaS service downstream so that the caller can troubleshoot the behavior of every recorded request.

The `sampled` flag has no restriction on its mutations except that it can only be mutated when [parent-id is updated](#parent-id).

The following are a set of suggestions that vendors *SHOULD* use to increase vendor interoperability.

- If a component made definitive recording decision - this decision *SHOULD* be reflected in the `sampled` flag.
- If a component needs to make a recording decision - it *SHOULD* respect the `sampled` flag value. [Security considerations](#security-considerations) *SHOULD* be applied to protect from abusive or malicious use of this flag.
- If a component deferred or delayed the decision and only a subset of telemetry will be recorded, the `sampled` flag should be propagated unchanged. It should be set to `0` as the default option when the trace is initiated by this component.

There are two additional options that vendors *MAY* follow:

- A component that makes a deferred or delayed recording decision may communicate the priority of a recording by setting `sampled` flag to `1` for a subset of requests.
- A component may also fall back to probability sampling and set the `sampled` flag to `1` for the subset of requests.

</div>

<div id="random-trace-id-flag" class="section">

<div class="header-wrapper">

###### 3.2.2.5.2 Random Trace ID Flag

<a href="#random-trace-id-flag" class="self-link" aria-label="Permalink for Section 3.2.2.5.2"></a>

</div>

The second least significant bit of the trace-flags field denotes the `random-trace-id` flag.

When starting or restarting a trace (that is, when the participant generates a new `trace-id`), the following rules apply:

- If that flag is set, at least the right-most 7 bytes of the `trace-id` *MUST* be selected randomly (or pseudo-randomly) with uniform distribution over the interval \[0..2^56-1\].
- If the flag is not set, the `trace-id` *MAY* still be randomly (or pseudo-randomly) generated.
- When unset, the `trace-id` *MAY* be generated in any way that satisfies the requirements of the [trace ID format](#trace-id).
- When at least the right-most 7 bytes of the `trace-id` are randomly (or pseudo-randomly) generated, the `random-trace-id` flag *SHOULD* be set to `1`.

When continuing a trace (that is, the incoming HTTP request had the `traceparent` header and the participant uses the same `trace-id` in the `traceparent` header on outgoing requests), the following rules apply:

- If the flag is set in the incoming `traceparent` header, it *MUST* also be set in all outgoing `traceparent` headers which use the same `trace-id`.
- If the flag is unset in the incoming `traceparent` header, it *MUST* also be unset in any outgoing `traceparent` headers which use the same `trace-id`.

This allows downstream consumers to implement features such as trace sampling or database sharding based on these bytes. For additional information, see [considerations for trace-id field generation](#considerations-for-trace-id-field-generation).

</div>

<div id="other-flags" class="section">

<div class="header-wrapper">

###### 3.2.2.5.3 Other Flags

<a href="#other-flags" class="self-link" aria-label="Permalink for Section 3.2.2.5.3"></a>

</div>

The behavior of other flags, such as (`00000100`) is not defined and is reserved for future use. Vendors *MUST* set those to zero.

</div>

</div>

</div>

<div id="examples-of-http-traceparent-headers" class="section">

<div class="header-wrapper">

#### 3.2.3 Examples of HTTP traceparent Headers

<a href="#examples-of-http-traceparent-headers" class="self-link" aria-label="Permalink for Section 3.2.3"></a>

</div>

*Valid traceparent when caller sampled this request:*

``` hljs
Value = 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01
base16(version) = 00
base16(trace-id) = 4bf92f3577b34da6a3ce929d0e0e4736
base16(parent-id) = 00f067aa0ba902b7
base16(trace-flags) = 01  // sampled
```

*Valid traceparent when caller didn’t sample this request:*

``` hljs
Value = 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00
base16(version) = 00
base16(trace-id) = 4bf92f3577b34da6a3ce929d0e0e4736
base16(parent-id) = 00f067aa0ba902b7
base16(trace-flags) = 00  // not sampled
```

</div>

<div id="versioning-of-traceparent" class="section">

<div class="header-wrapper">

#### 3.2.4 Versioning of traceparent

<a href="#versioning-of-traceparent" class="self-link" aria-label="Permalink for Section 3.2.4"></a>

</div>

This specification is opinionated about future versions of trace context. The current version of this specification assumes that future versions of the `traceparent` header will be additive to the current one.

Vendors *MUST* follow these rules when parsing headers with an unexpected format:

- Pass-through services should not analyze the version. They should expect that headers may have larger size limits in the future and only disallow prohibitively large headers.

- When the version prefix cannot be parsed (it's not 2 hex characters followed by a dash (`-`)), the implementation should restart the trace.

- If a higher version is detected, the implementation *SHOULD* try to parse it by trying the following:

  - If the size of the header is shorter than 55 characters, the vendor should not parse the header and should restart the trace.
  - Parse `trace-id` (from the first dash through the next 32 characters). Vendors *MUST* check that the 32 characters are hex, and that they are followed by a dash (`-`).
  - Parse `parent-id` (from the second dash at the 35th position through the next 16 characters). Vendors *MUST* check that the 16 characters are hex and followed by a dash.
  - Parse the `sampled` bit of `flags` (2 characters from the third dash). Vendors *MUST* check that the 2 characters are either at the end of the string or followed by a dash.

  If all three values were parsed successfully, the vendor should use them.

Vendors *MUST NOT* parse or assume anything about unknown fields for this version. Vendors *MUST* use these fields to construct the new `traceparent` field according to the highest version of the specification known to the implementation (in this specification it is `00`).

</div>

</div>

<div id="tracestate-header" class="section">

<div class="header-wrapper">

### 3.3 Tracestate Header

<a href="#tracestate-header" class="self-link" aria-label="Permalink for Section 3.3"></a>

</div>

The main purpose of the `tracestate` HTTP header is to provide additional vendor-specific trace identification information across different distributed tracing systems and is a companion header for the `traceparent` field. It also conveys information about the request’s position in multiple distributed tracing graphs.

If the vendor failed to parse `traceparent`, it *MUST NOT* attempt to parse `tracestate`. Note that the opposite is not true: failure to parse `tracestate` *MUST NOT* affect the parsing of `traceparent`.

The `tracestate` HTTP header *MUST NOT* be used for any properties that are not defined by a tracing system. \[<a href="#bib-baggage" class="bibref" data-link-type="biblio" title="Propagation format for distributed context: Baggage">BAGGAGE</a>\] *MAY* be used for defining and propagating such application level properties.

<div id="header-name-0" class="section">

<div class="header-wrapper">

#### 3.3.1 Header Name

<a href="#header-name-0" class="self-link" aria-label="Permalink for Section 3.3.1"></a>

</div>

Header name: `tracestate`

The header name is [ASCII case-insensitive](https://infra.spec.whatwg.org/#ascii-case-insensitive). That is, `TRACESTATE`, `TraceState`, and `tracestate` are considered the same header. The header name is a single word, it does not contain any delimiters such as a hyphen.

In order to increase interoperability across multiple protocols and encourage successful integration, tracing systems *SHOULD* encode the header name as [ASCII lowercase](https://infra.spec.whatwg.org/#ascii-lowercase).

</div>

<div id="tracestate-header-field-values" class="section">

<div class="header-wrapper">

#### 3.3.2 tracestate Header Field Values

<a href="#tracestate-header-field-values" class="self-link" aria-label="Permalink for Section 3.3.2"></a>

</div>

The `tracestate` field may contain any <a href="#dfn-opaque" id="ref-for-dfn-opaque-2" class="internalDFN" data-link-type="dfn|abstract-op">opaque</a> value in any of the keys. Tracestate *MAY* be sent or received as multiple header fields. Multiple tracestate header fields *MUST* be handled as specified by [RFC9110 Section 5.3 Field Order](https://httpwg.org/specs/rfc9110.html#name-field-order). The `tracestate` header *SHOULD* be sent as a single field when possible, but *MAY* be split into multiple header fields. When sending `tracestate` as multiple header fields, it *MUST* be split according to [RFC9110](https://httpwg.org/specs/rfc9110.html#name-field-order). When receiving multiple `tracestate` header fields, they *MUST* be combined into a single header according to [RFC9110](https://httpwg.org/specs/rfc9110.html#name-field-order).

This section uses the Augmented Backus-Naur Form (ABNF) notation of \[<a href="#bib-rfc5234" class="bibref" data-link-type="biblio" title="Augmented BNF for Syntax Specifications: ABNF">RFC5234</a>\], including the DIGIT rule in [appendix B.1 for RFC5234](https://www.rfc-editor.org/rfc/rfc5234#appendix-B.1). It also includes the `OWS` rule from [RFC9110 section 5.6.3](https://httpwg.org/specs/rfc9110.html#whitespace).

The `DIGIT` rule defines numbers `0`-`9`.

The `OWS` rule defines an optional whitespace character. To improve readability, it is used where zero or more whitespace characters might appear.

The caller *SHOULD* generate the optional whitespace as a single space; otherwise, a caller *SHOULD NOT* generate optional whitespace. See details in the [corresponding RFC](https://httpwg.org/specs/rfc9110.html#whitespace).

The `tracestate` field value is a `list` of `list-members` separated by commas (`,`). A `list-member` is a key/value pair separated by an equals sign (`=`). Spaces and horizontal tabs surrounding `list-member`s are ignored. There can be a maximum of 32 `list-member`s in a `list`. If adding an entry would cause the `tracestate` list to contain more than 32 `list-members` the right-most `list-member` should be removed from the list.

Empty and whitespace-only list members are allowed. Vendors *MUST* accept empty `tracestate` headers but *SHOULD* avoid sending them. Empty list members are allowed in `tracestate` because it is difficult for a vendor to recognize the empty value when multiple `tracestate` headers are sent. Whitespace characters are allowed for a similar reason, as some vendors automatically inject whitespace after a comma separator, even in the case of an empty header.

<div id="list" class="section">

<div class="header-wrapper">

##### 3.3.2.1 list

<a href="#list" class="self-link" aria-label="Permalink for Section 3.3.2.1"></a>

</div>

A simple example of a `list` with two `list-member`s might look like: `vendorname1=opaqueValue1,vendorname2=opaqueValue2`.

``` abnf
list  = list-member 0*31( OWS "," OWS list-member )
list-member = (key "=" value) / OWS
```

Identifiers for a `list` are short (up to 256 characters) textual identifiers.

</div>

<div id="list-members" class="section">

<div class="header-wrapper">

##### 3.3.2.2 list-members

<a href="#list-members" class="self-link" aria-label="Permalink for Section 3.3.2.2"></a>

</div>

A `list-member` contains a key/value pair.

<div id="key" class="section">

<div class="header-wrapper">

###### 3.3.2.2.1 Key

<a href="#key" class="self-link" aria-label="Permalink for Section 3.3.2.2.1"></a>

</div>

The key is an identifier that describes the vendor.

``` abnf
key = ( lcalpha / DIGIT ) 0*255 ( keychar )
keychar    = lcalpha / DIGIT / "_" / "-"/ "*" / "/" / "@"
lcalpha    = %x61-7A ; a-z
```

A `key` *MUST* begin with a lowercase letter or a digit and contain up to 256 characters including lowercase letters (`a`-`z`), digits (`0`-`9`), underscores (`_`), dashes (`-`), asterisks (`*`), forward slashes (`/`), and at signs (`@`).

</div>

<div id="value" class="section">

<div class="header-wrapper">

###### 3.3.2.2.2 Value

<a href="#value" class="self-link" aria-label="Permalink for Section 3.3.2.2.2"></a>

</div>

The value is an <a href="#dfn-opaque" id="ref-for-dfn-opaque-3" class="internalDFN" data-link-type="dfn|abstract-op">opaque</a> string containing up to 256 printable ASCII \[<a href="#bib-rfc0020" class="bibref" data-link-type="biblio" title="ASCII format for network interchange">RFC0020</a>\] characters (i.e., the range 0x20 to 0x7E) except comma (,) and (=). The string must end with a character which is not a space (0x20). Note that this also excludes tabs, newlines, carriage returns, etc. All leading spaces *MUST* be preserved as part of the value. All trailing spaces are considered to be optional whitespace characters not part of the value. Optional trailing whitespace *MAY* be excluded when propagating the header.

``` abnf
value    = 0*255(chr) nblk-chr
nblk-chr = %x21-2B / %x2D-3C / %x3E-7E
chr      = %x20 / nblk-chr
```

</div>

</div>

</div>

<div id="combined-header-value" class="section">

<div class="header-wrapper">

#### 3.3.3 Combined Header Value

<a href="#combined-header-value" class="self-link" aria-label="Permalink for Section 3.3.3"></a>

</div>

The `tracestate` value is the concatenation of trace graph key/value pairs.

Example: `vendorname1=opaqueValue1,vendorname2=opaqueValue2`

Only one entry per key is allowed. For example, if a vendor name is Congo and a trace started in their system and then went through a system named Rojo and later returned to Congo, the `tracestate` value would not be:

`congo=congosFirstPosition,rojo=rojosFirstPosition,congo=congosSecondPosition`

Instead, the entry would be rewritten to only include the most recent position: `congo=congosSecondPosition,rojo=rojosFirstPosition`

See [Mutating the tracestate Field](#mutating-the-tracestate-field) for details.

<div id="tracestate-limits" class="section">

<div class="header-wrapper">

##### 3.3.3.1 tracestate Limits:

<a href="#tracestate-limits" class="self-link" aria-label="Permalink for Section 3.3.3.1"></a>

</div>

Vendors *SHOULD* propagate at least 512 characters of a combined header. This length includes commas required to separate list items and optional white space (`OWS`) characters.

There are systems where propagating of 512 characters of `tracestate` may be expensive. In this case, the maximum size of the propagated `tracestate` header *SHOULD* be documented and explained. The cost of propagating `tracestate` *SHOULD* be weighted against the value of monitoring scenarios enabled for the end users.

In a situation where `tracestate` is truncated due to the total size of the header value, the vendor *MUST* truncate whole entries. Entries larger than `128` characters long *SHOULD* be removed first. Then entries *SHOULD* be removed starting from the end of `tracestate`. Other truncation strategies like safe list entries, blocked list entries, or size-based truncation *SHOULD NOT* be used.

</div>

</div>

<div id="examples-of-tracestate-http-headers" class="section">

<div class="header-wrapper">

#### 3.3.4 Examples of tracestate HTTP Headers

<a href="#examples-of-tracestate-http-headers" class="self-link" aria-label="Permalink for Section 3.3.4"></a>

</div>

Single tracing system (generic format):

``` http
tracestate: rojo=00f067aa0ba902b7
```

Multiple tracing systems (with different formatting):

``` http
tracestate: rojo=00f067aa0ba902b7,congo=t61rcWkgMzE
```

</div>

<div id="versioning-of-tracestate" class="section">

<div class="header-wrapper">

#### 3.3.5 Versioning of tracestate

<a href="#versioning-of-tracestate" class="self-link" aria-label="Permalink for Section 3.3.5"></a>

</div>

The version of `tracestate` is defined by the version prefix of `traceparent` header. Vendors need to attempt to parse `tracestate` if a higher version is detected, to the best of its ability. It is the vendor’s decision whether to use partially-parsed `tracestate` key/value pairs or not.

</div>

</div>

<div id="mutating-the-traceparent-field" class="section">

<div class="header-wrapper">

### 3.4 Mutating the traceparent Field

<a href="#mutating-the-traceparent-field" class="self-link" aria-label="Permalink for Section 3.4"></a>

</div>

A vendor receiving a request without a `traceparent` header *SHOULD* generate `traceparent` headers for outbound requests, effectively starting a new trace. A possible reason for not doing this could be a performance sensitive scenario when the vendor decides to not sample a request. Note that for most scenarios, vendors are expected to generate the header even when not sampling, to propagate the sampling decision downstream.

A vendor receiving a `traceparent` request header *MUST* send it to outgoing requests. It *MAY* mutate the value of this header before passing it to outgoing requests.

If the value of the `traceparent` field wasn't changed before propagation, `tracestate` *MUST NOT* be modified as well. Unmodified header propagation is typically implemented in pass-through services like proxies. This behavior may also be implemented in a service which currently does not collect distributed tracing information.

Following is the list of allowed mutations:

- **Update `parent-id`**: The value of [the parent-id field](#parent-id) can be set to the new value representing the ID of the current operation. This is the most typical mutation and should be considered a default.
- **Update `sampled`**: The value of [the sampled field](#trace-flags) reflects the caller's recording behavior: either trace data was dropped or may have been recorded out-of-band. This can be indicated by toggling the flag in both directions. This mutation gives the downstream vendor information about the likelihood that its parent's information was recorded. The `parent-id` field *MUST* be set to a new value with the `sampled` flag update.
- **Restart trace**: All properties (`trace-id`, `parent-id`, `trace-flags`) are regenerated. This mutation is used in services that are defined as a front gate into secure networks and eliminates a potential denial-of-service attack surface. Vendors *SHOULD* clean up `tracestate` collection on `traceparent` restart. There are rare cases when the original `tracestate` entries must be preserved after a restart. This typically happens when the `trace-id` is reverted back at some point of the trace flow, for instance, when it leaves the secure network. However, it *SHOULD* be an explicit decision, and not the default behavior.
- **Downgrade the version**: This version of the specification (`00`) [defines the behavior](#version) for a vendor that receives a `traceparent` header of a higher version. In this case, the first mutation is to downgrade the version of the header. Other mutations are allowed in combination with this one.

Vendors *MUST NOT* make any other mutations to the `traceparent` header.

</div>

<div id="mutating-the-tracestate-field" class="section">

<div class="header-wrapper">

### 3.5 Mutating the tracestate Field

<a href="#mutating-the-tracestate-field" class="self-link" aria-label="Permalink for Section 3.5"></a>

</div>

Vendors receiving a `tracestate` request header *MUST* send it to outgoing requests. It *MAY* mutate the value of this header before passing to outgoing requests. When mutating `tracestate`, the order of unmodified key/value pairs *MUST* be preserved. Modified keys *MUST* be moved to the beginning (left) of the list.

Following are allowed mutations:

- **Add a new key/value pair**. The new key/value pair *SHOULD* be added to the beginning of the list. Adding a key/value pair *MUST NOT* result in the same key being present multiple times.
- **Update an existing value**. The value for any given key can be updated. Modified keys *SHOULD* be moved to the beginning (left) of the list.
- **Delete a key/value pair**. Any key/value pair *MAY* be deleted. Vendors *SHOULD NOT* delete keys that were not generated by them. The deletion of an unknown key/value pair will break correlation in other systems. This mutation enables three scenarios. The first is that proxies can block certain `tracestate` keys for privacy and security concerns. The second scenario is a truncation of long `tracestate`s. Finally, vendors *MAY* also discard duplicate keys that were not generated by them.

</div>

</div>

<div id="processing-model" class="section informative">

<div class="header-wrapper">

## 4. Processing Model

<a href="#processing-model" class="self-link" aria-label="Permalink for Section 4."></a>

</div>

*This section is non-normative.*

This section provides a step-by-step example of a tracing vendor receiving a request with trace context headers, processing the request and then potentially forwarding it. This description can be used as a reference when implementing a trace context-compliant tracing system, middleware (like a proxy or messaging bus), or a cloud service.

<div id="processing-model-for-working-with-trace-context-request-header" class="section">

<div class="header-wrapper">

### 4.1 Processing Model for Working with Trace Context Request Header

<a href="#processing-model-for-working-with-trace-context-request-header" class="self-link" aria-label="Permalink for Section 4.1"></a>

</div>

This processing model describes the behavior of a vendor that modifies and forwards trace context headers. How the model works depends on whether or not a `traceparent` header is received.

<div id="no-traceparent-received" class="section">

<div class="header-wrapper">

#### 4.1.1 No traceparent Received

<a href="#no-traceparent-received" class="self-link" aria-label="Permalink for Section 4.1.1"></a>

</div>

If no traceparent header is received:

1.  The vendor checks an incoming request for a `traceparent` and a `tracestate` header.
2.  Because the `traceparent` header is not received, the vendor creates a new `trace-id` and `parent-id` that represents the current request. (Note: If the vendor does not sample this request and wants to communicate that sampling decision downstream via the `sampled` flag, the vendor *MAY* create a `trace-id` and `parent-id` that are not associated with any actual trace data. The vendor *MAY* also decide to not communicate the sampling decision downstream.)
3.  If a `tracestate` header is received without an accompanying `traceparent` header, it is invalid and *MUST* be discarded.
4.  The vendor *SHOULD* create a new `tracestate` header and add a new key/value pair.
5.  The vendor sets the `traceparent` and `tracestate` header for the outgoing request.

</div>

<div id="a-traceparent-is-received" class="section">

<div class="header-wrapper">

#### 4.1.2 A traceparent is Received

<a href="#a-traceparent-is-received" class="self-link" aria-label="Permalink for Section 4.1.2"></a>

</div>

If a `traceparent` header is received:

1.  The vendor checks an incoming request for a `traceparent` and a `tracestate` header.
2.  Because the `traceparent` header *is present*, the vendor tries to parse the version of the `traceparent` header.
    1.  If the *version cannot be parsed*, the vendor creates a new `traceparent` header and deletes `tracestate`.
    2.  If the *version number is higher* than supported by the tracer, the vendor uses the format defined in this specification (`00`) to parse `trace-id` and `parent-id`. The vendor will only parse the `trace-flags` values supported by this version of this specification and ignore all other values. If parsing fails, the vendor creates a new `traceparent` header and deletes the `tracestate`. Vendors will set all unparsed / unknown `trace-flags` to 0 on outgoing requests.
    3.  If the vendor *supports the version number*, it validates `trace-id` and `parent-id`. If either `trace-id`, `parent-id` or `trace-flags` are invalid, the vendor creates a new `traceparent` header and deletes `tracestate`.
3.  The vendor *MAY* validate the `tracestate` header. If the `tracestate` header cannot be parsed the vendor *MAY* discard the entire header. Invalid `tracestate` entries *MAY* also be discarded.
4.  For each outgoing request the vendor performs the following steps:
    1.  The vendor *MUST* modify the `traceparent` header:

        - **Update `parent-id`:** The value of property `parent-id` *MUST* be set to a value representing the ID of the current operation.
        - **Update `sampled`:** The value of `sampled` reflects the caller's recording behavior. The value of the `sampled` flag of `trace-flags` *MAY* be set to `1` if the trace data is likely to be recorded or to `0` otherwise. Setting the flag is no guarantee that the trace will be recorded but increases the likeliness of end-to-end recorded traces.

    2.  The vendor *MAY* modify the `tracestate` header:

        - **Update a key value:** The value of any key can be updated. Modified keys *MUST* be moved to the beginning (left) of the list.
        - **Add a new key/value pair:** The new key-value pair *MUST* be added to the beginning (left) of the list.
        - **Delete a key/value pair:** Any key/value pair *MAY* be deleted. Vendors *SHOULD NOT* delete keys that weren't generated by themselves. Deletion of any key/value pair *MAY* break correlation in other systems.

    3.  The vendor sets the `traceparent` and `tracestate` header for the outgoing request.

</div>

<div id="alternative-processing" class="section">

<div class="header-wrapper">

#### 4.1.3 Alternative Processing

<a href="#alternative-processing" class="self-link" aria-label="Permalink for Section 4.1.3"></a>

</div>

The processing model above describes the complete set of steps for processing trace context headers. There are, however, situations when a vendor might only support a subset of the steps described above. Proxies or messaging middleware *MAY* decide not to modify the `traceparent` headers but remove invalid headers or add additional information to `tracestate`.

</div>

</div>

</div>

<div id="other-communication-protocols" class="section">

<div class="header-wrapper">

## 5. Other Communication Protocols

<a href="#other-communication-protocols" class="self-link" aria-label="Permalink for Section 5."></a>

</div>

While trace context is defined for HTTP, the authors acknowledge it is also relevant for other communication protocols. Extensions of this specification, as well as specifications produced by external organizations, define the format of trace context serialization and deserialization for other protocols. Note that these extensions may be at a different maturity level than this specification.

Please refer to the \[<a href="#bib-trace-context-protocols-registry" class="bibref" data-link-type="biblio" title="Trace Context Protocols Registry">trace-context-protocols-registry</a>\] for the details of trace context implementation for other protocols.

</div>

<div id="privacy-considerations" class="section">

<div class="header-wrapper">

## 6. Privacy Considerations

<a href="#privacy-considerations" class="self-link" aria-label="Permalink for Section 6."></a>

</div>

Requirements to propagate headers to downstream services, as well as storing values of these headers, open up potential privacy concerns. Tracing vendors *MUST NOT* use `traceparent` and `tracestate` fields for any personally identifiable or otherwise sensitive information. The only purpose of these fields is to enable trace correlation.

Vendors *MUST* assess the risk of header abuse. This section provides some considerations and initial assessment of the risk associated with storing and propagating these headers. Tracing vendors may choose to inspect and remove sensitive information from the fields before allowing the tracing system to execute code that can potentially propagate or store these fields. All mutations should, however, conform to the list of mutations defined in this specification.

<div id="privacy-of-traceparent-field" class="section">

<div class="header-wrapper">

### 6.1 Privacy of traceparent field

<a href="#privacy-of-traceparent-field" class="self-link" aria-label="Permalink for Section 6.1"></a>

</div>

The `traceparent` field *MUST NOT* contain any personally identifiable information. One way to achieve this is to randomly generate all trace IDs using a random number generator that does not expose any personally identifiable information. Any random number generator used for generating trace IDs *MUST NOT* rely on any information as input or seed state that can potentially be personally identifiable.

Another privacy risk of the `traceparent` field is the ability to correlate requests made as part of a single transaction. A downstream service may track and correlate two or more requests made in a single transaction and may make assumptions about the identity of the caller of a request based on information from another request.

Note that these privacy concerns of the `traceparent` field are theoretical rather than practical. Some services initiating or receiving a request *MAY* choose to restart a `traceparent` field to eliminate those risks completely. Vendors *SHOULD* find a way to minimize the number of <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-6" class="internalDFN" data-link-type="dfn">distributed trace</a> restarts to promote interoperability of tracing vendors. Instead of restarts, different techniques may be used. For example, services may define trust boundaries of upstream and downstream connections and the level of exposure that any requests may bring. For instance, a vendor might only restart `traceparent` for authentication requests from or to external services.

Services may also define an algorithm and audit mechanism to validate the randomness of incoming or outgoing random numbers in the `traceparent` field. Note that this algorithm is services-specific and not a part of this specification. One example might be a temporal algorithm where a reversible hash function is applied to the current clock time. The receiver can validate that the time is within agreed upon boundaries, meaning the random number was generated with the required algorithm and in fact doesn't contain any personally identifiable information.

</div>

<div id="privacy-of-tracestate-field" class="section">

<div class="header-wrapper">

### 6.2 Privacy of tracestate field

<a href="#privacy-of-tracestate-field" class="self-link" aria-label="Permalink for Section 6.2"></a>

</div>

The `tracestate` field may contain any <a href="#dfn-opaque" id="ref-for-dfn-opaque-4" class="internalDFN" data-link-type="dfn|abstract-op">opaque</a> value in any of the keys. The main purpose of this header is to provide additional vendor-specific trace-identification information across different distributed tracing systems.

Vendors *MUST NOT* include any personally identifiable information in the `tracestate` header.

Vendors extremely sensitive to personal information exposure *MAY* implement selective removal of values corresponding to the unknown keys. Vendors *SHOULD NOT* mutate the `tracestate` field, as it defeats the purpose of allowing multiple tracing systems to collaborate.

</div>

<div id="other-risks" class="section">

<div class="header-wrapper">

### 6.3 Other risks

<a href="#other-risks" class="self-link" aria-label="Permalink for Section 6.3"></a>

</div>

When vendors include `traceparent` and `tracestate` headers in responses, these values may inadvertently be passed to cross-origin callers. Vendors should ensure that they include only these response headers when responding to systems that participated in the trace.

</div>

</div>

<div id="security-considerations" class="section">

<div class="header-wrapper">

## 7. Security Considerations

<a href="#security-considerations" class="self-link" aria-label="Permalink for Section 7."></a>

</div>

There are two types of potential security risks associated with this specification: information exposure and denial-of-service attacks against the vendor.

Vendors relying on `traceparent` and `tracestate` headers should also follow all best practices for parsing potentially malicious headers, including checking for header length and content of header values. These practices help to avoid buffer overflow and HTML injection attacks.

<div id="information-exposure" class="section">

<div class="header-wrapper">

### 7.1 Information Exposure

<a href="#information-exposure" class="self-link" aria-label="Permalink for Section 7.1"></a>

</div>

As mentioned in the privacy section, information in the `traceparent` and `tracestate` headers may carry information that can be considered sensitive. For example, `traceparent` may allow one request to be correlated to the data sent with another request, or the `tracestate` header may imply the version of monitoring software used by the caller. This information could potentially be used to create a larger attack.

Application owners should either ensure that no proprietary or confidential information is stored in `tracestate`, or they should ensure that `tracestate` isn't present in requests to external systems.

</div>

<div id="denial-of-service" class="section">

<div class="header-wrapper">

### 7.2 Denial of Service

<a href="#denial-of-service" class="self-link" aria-label="Permalink for Section 7.2"></a>

</div>

When distributed tracing is enabled on a service with a public API and naively continues any trace with the `sampled` flag set, a malicious attacker could overwhelm an application with tracing overhead, forge `trace-id` collisions that make monitoring data unusable, or run up your tracing bill with your SaaS tracing vendor.

Tracing vendors and platforms should account for these situations and make sure that checks and balances are in place to protect denial of monitoring by malicious or badly authored callers.

One example of such protection may be different tracing behavior for authenticated and unauthenticated requests. Various rate limiters for data recording can also be implemented.

</div>

<div id="other-risks-0" class="section">

<div class="header-wrapper">

### 7.3 Other Risks

<a href="#other-risks-0" class="self-link" aria-label="Permalink for Section 7.3"></a>

</div>

Application owners need to make sure to test all code paths leading to the sending of `traceparent` and `tracestate` headers. For example, in single page browser applications, it is typical to make cross-origin requests. If one of these code paths leads to `traceparent` and `tracestate` headers being sent by cross-origin calls that are restricted using [`Access-Control-Allow-Headers`](https://fetch.spec.whatwg.org/#http-access-control-request-headers) \[<a href="#bib-fetch" class="bibref" data-link-type="biblio" title="Fetch Standard">FETCH</a>\], it may fail.

</div>

</div>

<div id="considerations-for-trace-id-field-generation" class="section informative">

<div class="header-wrapper">

## 8. Considerations for trace-id field generation

<a href="#considerations-for-trace-id-field-generation" class="self-link" aria-label="Permalink for Section 8."></a>

</div>

*This section is non-normative.*

This section suggests some best practices to consider when platform or tracing vendor implement `trace-id` generation and propagation algorithms. These practices will ensure better interoperability of different systems.

<div id="uniqueness-of-trace-id" class="section">

<div class="header-wrapper">

### 8.1 Uniqueness of `trace-id`

<a href="#uniqueness-of-trace-id" class="self-link" aria-label="Permalink for Section 8.1"></a>

</div>

The value of `trace-id` *SHOULD* be globally unique. This field is typically used for unique identification of a <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-7" class="internalDFN" data-link-type="dfn">distributed trace</a>. It is common for <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-8" class="internalDFN" data-link-type="dfn">distributed traces</a> to span various components, including, for example, cloud services. Cloud services tend to serve variety of clients and have a very high throughput of requests. So global uniqueness of `trace-id` is important, even when local uniqueness might seem like a good solution.

</div>

<div id="randomness-of-trace-id" class="section">

<div class="header-wrapper">

### 8.2 Randomness of `trace-id`

<a href="#randomness-of-trace-id" class="self-link" aria-label="Permalink for Section 8.2"></a>

</div>

Randomly generated value of `trace-id` *SHOULD* be preferred over other algorithms of generating a globally unique identifiers. Randomness of `trace-id` addresses some [security](#security-considerations) and [privacy concerns](#privacy-considerations) of exposing unwanted information. Randomness also allows tracing vendors to base sampling decisions on `trace-id` field value and avoid propagating an additional sampling context.

If the `random-trace-id` flag is set, at least the right-most 7 bytes of the `trace-id` *MUST* be selected randomly (or pseudo-randomly) with uniform distribution over the interval \[0..2^56-1\].

As shown in the next section, if part of the `trace-id` is nonrandom, it is important for the random part of the `trace-id` to be as far right in the `trace-id` as possible for better inter-operability with some existing systems.

</div>

<div id="handling-trace-id-for-compliant-platforms-with-shorter-internal-identifiers" class="section">

<div class="header-wrapper">

### 8.3 Handling `trace-id` for compliant platforms with shorter internal identifiers

<a href="#handling-trace-id-for-compliant-platforms-with-shorter-internal-identifiers" class="self-link" aria-label="Permalink for Section 8.3"></a>

</div>

There are tracing systems which use a `trace-id` that is shorter than 16 bytes, which are still willing to adopt this specification.

If such a system is capable of propagating a fully compliant `trace-id`, even while still requiring a shorter, non-compliant identifier for internal purposes, the system is encouraged to utilize the `tracestate` header to propagate the additional internal identifier. However, if a system would instead prefer to use the internal identifier as the basis for a fully compliant `trace-id`, it *SHOULD* be incorporated at the as rightmost part of a `trace-id`. For example, tracing system may receive `234a5bcd543ef3fa53ce929d0e0e4736` as a `trace-id`, hovewer internally it will use `53ce929d0e0e4736` as an identifier.

</div>

<div id="interoperating-with-existing-systems-which-use-shorter-identifiers" class="section">

<div class="header-wrapper">

### 8.4 Interoperating with existing systems which use shorter identifiers

<a href="#interoperating-with-existing-systems-which-use-shorter-identifiers" class="self-link" aria-label="Permalink for Section 8.4"></a>

</div>

There are tracing systems which are not capable of propagating the entire 16 bytes of a `trace-id`. For better interoperability between a fully compliant systems with these existing systems, the following practices are recommended:

1.  When a system creates an outbound message and needs to generate a fully compliant 16 bytes `trace-id` from a shorter identifier, it *SHOULD* left pad the original identifier with zeroes. For example, the identifier `53ce929d0e0e4736`, *SHOULD* be converted to `trace-id` value `000000000000000053ce929d0e0e4736`. If the resultant `trace-id` value does not satisfy the constraints of the `random-trace-id` flag, the flag *MUST* be set to `0`.
2.  When a system receives an inbound message and needs to convert the 16 bytes `trace-id` to a shorter identifier, the rightmost part of `trace-id` *SHOULD* be used as this identifier. For instance, if the value of `trace-id` was `234a5bcd543ef3fa53ce929d0e0e4736` on an incoming request, tracing system *SHOULD* use identifier with the value of `53ce929d0e0e4736`.

Similar transformations are expected when tracing system converts other distributed trace context propagation formats to W3C Trace Context. Shorter identifiers *SHOULD* be left padded with zeros when converted to 16 bytes `trace-id` and rightmost part of `trace-id` *SHOULD* be used as a shorter identifier.

Note, many existing systems that are not capable of propagating the whole `trace-id` will not propagate `tracestate` header either. However, such system can still use `tracestate` header to propagate additional data that is known by this system. For example, some systems use two flags indicating whether distributed trace needs to be recorded or not. In this case one flag can be send as `sampled` flag of `traceparent` header and `tracestate` can be used to send and receive an additional flag. Compliant systems will propagate this flag along all other key/value pairs. Existing systems which are not capable of `tracestate` propagation will truncate all additional values from `tracestate` and only pass along that flag.

</div>

</div>

<div id="considerations-for-span-id-field-generation" class="section informative">

<div class="header-wrapper">

## 9. Considerations for `span-id` field generation

<a href="#considerations-for-span-id-field-generation" class="self-link" aria-label="Permalink for Section 9."></a>

</div>

*This section is non-normative.*

This section suggests some practices to consider when implementing `span-id` generation algorithms to ensure interoperability between different systems.

<div id="uniqueness-of-span-id" class="section">

<div class="header-wrapper">

### 9.1 Uniqueness of `span-id`

<a href="#uniqueness-of-span-id" class="self-link" aria-label="Permalink for Section 9.1"></a>

</div>

The value of `span-id` *SHOULD* be unique within a <a href="#dfn-distributed-traces" id="ref-for-dfn-distributed-traces-9" class="internalDFN" data-link-type="dfn">distributed trace</a>. If the value of `span-id` is not unique within a distributed trace, parent-child relationships between spans within the distributed trace may be ambiguous.

</div>

<div id="randomness-of-span-id" class="section">

<div class="header-wrapper">

### 9.2 Randomness of `span-id`

<a href="#randomness-of-span-id" class="self-link" aria-label="Permalink for Section 9.2"></a>

</div>

Values of `span-id` *SHOULD* be randomly generated. Randomness of `span-id` addresses some [security](#security-considerations) and [privacy concerns](#privacy-considerations) of exposing unwanted information. Randomness also ensures a high probability, though not a guarantee, of uniqueness within a distributed trace.

</div>

</div>

<div id="acknowledgments" class="section appendix">

<div class="header-wrapper">

## A. Acknowledgments

<a href="#acknowledgments" class="self-link" aria-label="Permalink for Appendix A."></a>

</div>

Thanks to Adrian Cole, Christoph Neumüller, Daniel Khan, Erika Arnold, Fabian Lange, Matthew Wear, Philippe Le Hegaret, Reiley Yang, Ted Young, Tyler Benson, and Victor Soares for their contributions to this work.

</div>

<div id="glossary" class="section informative">

<div class="header-wrapper">

## B. Glossary

<a href="#glossary" class="self-link" aria-label="Permalink for Section B."></a>

</div>

*This section is non-normative.*

<span id="dfn-distributed-traces" class="dfn" lt="distributed traces|Distributed trace" tabindex="0" aria-haspopup="dialog" dfn-type="dfn">Distributed trace</span>  
A distributed trace is a set of events, triggered as a result of a single logical operation, consolidated across various components of an application. A distributed trace contains events that cross process, network and security boundaries. A distributed trace may be initiated when someone presses a button to start an action on a website - in this example, the trace will represent calls made between the downstream services that handled the chain of requests initiated by this button being pressed.

<!-- -->

<span id="dfn-opaque" class="dfn" lt="opaque|Opaque value" tabindex="0" aria-haspopup="dialog" dfn-type="dfn">Opaque value</span>  
An opaque value refers to a value that can only be understood or processed in any way by the distributed trace participant that generated this value. Any other participant must treat it as a blob of bytes.

</div>

<div id="references" class="section appendix">

<div class="header-wrapper">

## C. References

<a href="#references" class="self-link" aria-label="Permalink for Appendix C."></a>

</div>

<div id="normative-references" class="section">

<div class="header-wrapper">

### C.1 Normative references

<a href="#normative-references" class="self-link" aria-label="Permalink for Appendix C.1"></a>

</div>

\[BAGGAGE\]  
[Propagation format for distributed context: Baggage](https://www.w3.org/TR/baggage/). Sergey Kanzhelev; Yuri Shkuro; Daniel Dyla; J. Kalyana Sundaram. W3C. 28 February 2024. W3C Working Draft. URL: <https://www.w3.org/TR/baggage/>

\[BIT-FIELD\]  
[8-bit field](https://en.wikipedia.org/wiki/Bit_field). Wikipedia. URL: <https://en.wikipedia.org/wiki/Bit_field>

\[FETCH\]  
[Fetch Standard](https://fetch.spec.whatwg.org/). Anne van Kesteren. WHATWG. Living Standard. URL: <https://fetch.spec.whatwg.org/>

\[RFC0020\]  
[ASCII format for network interchange](https://www.rfc-editor.org/rfc/rfc20). V.G. Cerf. IETF. October 1969. Internet Standard. URL: <https://www.rfc-editor.org/rfc/rfc20>

\[RFC2119\]  
[Key words for use in RFCs to Indicate Requirement Levels](https://www.rfc-editor.org/rfc/rfc2119). S. Bradner. IETF. March 1997. Best Current Practice. URL: <https://www.rfc-editor.org/rfc/rfc2119>

\[RFC5234\]  
[Augmented BNF for Syntax Specifications: ABNF](https://www.rfc-editor.org/rfc/rfc5234). D. Crocker, Ed.; P. Overell. IETF. January 2008. Internet Standard. URL: <https://www.rfc-editor.org/rfc/rfc5234>

\[RFC8174\]  
[Ambiguity of Uppercase vs Lowercase in RFC 2119 Key Words](https://www.rfc-editor.org/rfc/rfc8174). B. Leiba. IETF. May 2017. Best Current Practice. URL: <https://www.rfc-editor.org/rfc/rfc8174>

\[RFC9110\]  
[HTTP Semantics](https://httpwg.org/specs/rfc9110.html). R. Fielding, Ed.; M. Nottingham, Ed.; J. Reschke, Ed.. IETF. June 2022. Internet Standard. URL: <https://httpwg.org/specs/rfc9110.html>

\[trace-context-protocols-registry\]  
[Trace Context Protocols Registry](https://www.w3.org/TR/trace-context-protocols-registry/). Sergey Kanzhelev; Philippe Le Hegaret. W3C. 19 November 2019. W3C Working Group Note. URL: <https://www.w3.org/TR/trace-context-protocols-registry/>

</div>

</div>

[↑](#title)

<div id="dfn-panel-for-dfn-distributed-traces" class="dfn-panel" hidden="" role="dialog" aria-modal="true" aria-label="Links in this document to definition: Distributed trace">

<span class="caret"></span>

<div>

<a href="#dfn-distributed-traces" class="self-link" aria-label="Permalink for definition: Distributed trace. Activate to close this dialog.">Permalink</a>

</div>

**Referenced in:**

- [§ 2.1 Problem Statement](#ref-for-dfn-distributed-traces-1 "§ 2.1 Problem Statement")
- [§ 3. Trace Context HTTP Request Headers Format](#ref-for-dfn-distributed-traces-2 "§ 3. Trace Context HTTP Request Headers Format")
- [§ 3.2.2.3 trace-id](#ref-for-dfn-distributed-traces-3 "§ 3.2.2.3 trace-id")
- [§ 3.2.2.5.1 Sampled flag](#ref-for-dfn-distributed-traces-4 "§ 3.2.2.5.1 Sampled flag") [(2)](#ref-for-dfn-distributed-traces-5 "Reference 2")
- [§ 6.1 Privacy of traceparent field](#ref-for-dfn-distributed-traces-6 "§ 6.1 Privacy of traceparent field")
- [§ 8.1 Uniqueness of trace-id](#ref-for-dfn-distributed-traces-7 "§ 8.1 Uniqueness of trace-id") [(2)](#ref-for-dfn-distributed-traces-8 "Reference 2")
- [§ 9.1 Uniqueness of span-id](#ref-for-dfn-distributed-traces-9 "§ 9.1 Uniqueness of span-id")

</div>

<div id="dfn-panel-for-dfn-opaque" class="dfn-panel" hidden="" role="dialog" aria-modal="true" aria-label="Links in this document to definition: Opaque value">

<span class="caret"></span>

<div>

<a href="#dfn-opaque" class="self-link" aria-label="Permalink for definition: Opaque value. Activate to close this dialog.">Permalink</a>

</div>

**Referenced in:**

- [§ 3.1 Relationship Between the Headers](#ref-for-dfn-opaque-1 "§ 3.1 Relationship Between the Headers")
- [§ 3.3.2 tracestate Header Field Values](#ref-for-dfn-opaque-2 "§ 3.3.2 tracestate Header Field Values")
- [§ 3.3.2.2.2 Value](#ref-for-dfn-opaque-3 "§ 3.3.2.2.2 Value")
- [§ 6.2 Privacy of tracestate field](#ref-for-dfn-opaque-4 "§ 6.2 Privacy of tracestate field")

</div>
