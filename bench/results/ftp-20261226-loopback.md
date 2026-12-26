fsfast's HTTP client: reqwest (nothing asked for).

### ftp

| workload | unit | fsfast | reference | opendal | ftplib | pycurl | aioftp | curl | lftp | aria2c | fsfast / ref |
|---|---|---|---|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 1,713 (1,891) | 891 (918) | 258 (764) | 1,176 (1,295) | 1,228 (1,360) | 930 (956) |  |  |  | 1.92x |
| W1 seq-read-open | MB/s | 1,618 (1,846) | error | 474 (586) | 1,040 (1,052) | 981 (1,022) | 786 (808) |  |  |  |  |
| W1 seq-get | MB/s | 1,260 (1,449) | 1,048 (1,111) | 466 (571) | 1,268 (1,459) | 1,110 (1,219) | 876 (928) | 136 (138) | 151 (170) | 170 (200) | 1.20x |
| W2 seq-write | MB/s | 1,937 (2,012) | 1,031 (1,181) | 811 (814) | 1,200 (1,274) | 1,059 (1,108) | 1,076 (1,113) | 132 (133) | 130 (135) |  | 1.88x |
| W3 small-read | ops/s | 6,073 (6,575) | 2,255 (2,281) | error | 2,039 (2,106) | 4,301 (4,418) | error | 161 (239) | 226 (226) | error | 2.69x |
| W4 small-write | ops/s | 5,652 (5,888) | 1,621 (1,645) | 1,897 (1,938) | 505 (567) | 4,469 (4,513) | 1,292 (1,296) | 1,815 (1,847) | 405 (1,391) |  | 3.49x |
| W5 metadata-info | ops/s | 5,113 (6,921) | 14,281 (14,511) | 188 (192) | 6,992 (7,127) | 6,592 (6,917) | 3,236 (3,275) |  |  |  | 0.36x |
| W5 metadata-ls | entries/s | 21,917 (22,366) | 22,191 (22,784) | 31,994 (42,176) | 22,259 (22,840) | 22,979 (22,998) | 21,163 (21,312) | 2,099 (2,102) | 2,052 (2,056) |  | 0.99x |
| W5 metadata-find | entries/s | 19,450 (20,829) | 21,807 (21,985) | 40,614 (41,092) | 22,268 (22,476) | 22,036 (22,283) | 20,476 (20,601) |  |  |  | 0.89x |
| W6 random-read | MB/s | 82.3 (112) | error | 131 (134) | 95.3 (95.9) | 1.94 (3.38) | 1.27 (1.71) |  |  |  |  |
| W7 copy | MB/s | 557 (621) | 488 (495) | 222 (224) | 533 (551) | 485 (502) | 380 (412) |  |  |  | 1.14x |
| W8 delete | ops/s | 18,056 (20,003) | 144 (147) | 9,148 (9,478) | 8,401 (8,567) | 9,821 (10,313) | 3,873 (3,890) | 3,240 (3,265) | 3,146 (3,147) |  | 125.10x |

Peak memory of the process in MiB: fsfast 110, reference 167, opendal 1,198, ftplib 120, pycurl 124, aioftp 131.

### ftp-list

| workload | unit | fsfast | reference | opendal | ftplib | pycurl | aioftp | curl | lftp | aria2c | fsfast / ref |
|---|---|---|---|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 1,552 (1,719) | 829 (1,175) | 291 (605) | 1,265 (1,300) | 1,266 (1,331) | 926 (964) |  |  |  | 1.87x |
| W1 seq-read-open | MB/s | 1,681 (1,865) | 868 (897) | 439 (561) | 1,049 (1,122) | 1,045 (1,086) | 740 (746) |  |  |  | 1.94x |
| W1 seq-get | MB/s | 1,384 (1,403) | 1,106 (1,117) | 597 (657) | 1,229 (1,255) | 1,124 (1,230) | 883 (891) | 638 (667) | 616 (639) | 489 (506) | 1.25x |
| W2 seq-write | MB/s | 1,555 (1,878) | 1,207 (1,316) | 740 (802) | 1,048 (1,057) | 1,047 (1,062) | 1,068 (1,190) | 591 (595) | 594 (608) |  | 1.29x |
| W3 small-read | ops/s | 4,662 (4,724) | 1,925 (1,973) | 2,775 (2,780) | 2,350 (2,396) | 4,284 (4,660) | 1,284 (1,314) | 2,319 (2,463) | 1,680 (1,721) | 3.32 (3.32) | 2.42x |
| W4 small-write | ops/s | 4,346 (4,645) | 1,502 (1,650) | 2,546 (2,559) | 2,768 (2,833) | 3,501 (3,531) | 1,240 (1,282) | 2,308 (2,474) | 1,598 (1,781) |  | 2.89x |
| W5 metadata-info | ops/s | 52,193 (58,529) | 36,696 (41,138) | 637 (647) | 16,402 (16,680) | 8,099 (8,184) | 77.7 (80.8) |  |  |  | 1.42x |
| W5 metadata-ls | entries/s | 149,782 (159,611) | 168,227 (175,278) | 117,437 (126,736) | 155,504 (156,857) | 184,009 (192,145) | 21,560 (22,753) | 21,938 (22,263) | 9,487 (9,927) |  | 0.89x |
| W5 metadata-find | entries/s | 124,435 (125,350) | 135,457 (146,386) | 105,871 (113,541) | 151,901 (156,419) | 171,378 (173,895) | 21,434 (21,981) |  |  |  | 0.92x |
| W6 random-read | MB/s | 121 (123) | 76.9 (77.8) | 151 (180) | 109 (135) | 7.10 (7.19) | 6.52 (6.61) |  |  |  | 1.57x |
| W7 copy | MB/s | 606 (663) | 413 (451) | 227 (239) | 499 (507) | 442 (501) | 344 (361) |  |  |  | 1.47x |
| W8 delete | ops/s | 14,551 (15,541) | 540 (552) | 14,043 (14,114) | 8,264 (8,366) | 9,463 (9,533) | 3,596 (3,715) | 2,745 (2,858) | 2,584 (2,668) |  | 26.93x |

Peak memory of the process in MiB: fsfast 110, reference 166, opendal 1,073, ftplib 116, pycurl 125, aioftp 134.

### ftp-tls

| workload | unit | fsfast | reference | opendal | ftplib | pycurl | curl | lftp | fsfast / ref |
|---|---|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 816 (820) |  | 448 (549) | 838 (856) | 1,016 (1,017) |  |  |  |
| W1 seq-read-open | MB/s | 883 (896) |  | 492 (565) | 802 (850) | 738 (896) |  |  |  |
| W1 seq-get | MB/s | 857 (861) |  | 200 (470) | 870 (994) | 1,164 (1,216) | 134 (136) | 129 (136) |  |
| W2 seq-write | MB/s | 833 (902) |  | error | 670 (684) | 701 (702) | 122 (123) | 117 (155) |  |
| W3 small-read | ops/s | 3,434 (3,468) |  |  | 1,288 (1,312) | 1,688 (1,957) | error | 69.9 (75.0) |  |
| W4 small-write | ops/s | 3,105 (3,227) |  | error | 86.8 (86.9) | 1,658 (1,911) | error | 315 (509) |  |
| W5 metadata-info | ops/s | 3,862 (4,039) |  |  | 6,747 (6,840) | 5,342 (5,715) |  |  |  |
| W5 metadata-ls | entries/s | 21,501 (21,837) |  |  | 20,632 (20,728) | 21,034 (21,582) | 2,070 (2,076) | 1,735 (2,278) |  |
| W5 metadata-find | entries/s | 20,810 (21,064) |  |  | 21,096 (21,132) | 20,756 (21,037) |  |  |  |
| W6 random-read | MB/s | 61.4 (63.4) |  | error | 3.72 (21.8) | 0.83 (1.11) |  |  |  |
| W7 copy | MB/s | 475 (507) |  |  | 313 (321) | 293 (317) |  |  |  |
| W8 delete | ops/s | 19,050 (19,341) |  | error | 6,721 (6,735) | 9,715 (9,842) | 2,961 (2,969) | 1,818 (1,894) |  |

Peak memory of the process in MiB: fsfast 112, reference 50, opendal 1,520, ftplib 120, pycurl 126.

### ftp-list-tls

| workload | unit | fsfast | reference | opendal | ftplib | pycurl | curl | lftp | fsfast / ref |
|---|---|---|---|---|---|---|---|---|---|
| W1 seq-read | MB/s | 506 (511) |  | 381 (426) | 546 (552) | 541 (562) |  |  |  |
| W1 seq-read-open | MB/s | 533 (542) |  | 373 (397) | 494 (501) | 512 (524) |  |  |  |
| W1 seq-get | MB/s | 493 (515) |  | 404 (426) | 543 (545) | 574 (588) | 394 (397) | 277 (293) |  |
| W2 seq-write | MB/s | 227 (230) |  | 196 (198) | 220 (222) | 210 (212) | 181 (187) | 160 (165) |  |
| W3 small-read | ops/s | 2,705 (2,712) |  | 1,369 (1,394) | 1,434 (1,495) | 1,992 (2,002) | error | 77.9 (78.8) |  |
| W4 small-write | ops/s | 2,183 (2,469) |  | 358 (532) | 87.0 (87.1) | 1,842 (1,881) | error | 421 (432) |  |
| W5 metadata-info | ops/s | 40,419 (42,370) |  | 287 (301) | 9,084 (9,152) | 4,202 (4,335) |  |  |  |
| W5 metadata-ls | entries/s | 119,344 (125,602) |  | 103,387 (103,877) | 142,223 (142,613) | 147,939 (149,584) | 18,852 (19,016) | 3,907 (3,921) |  |
| W5 metadata-find | entries/s | 98,140 (111,515) |  | 93,882 (97,583) | 120,244 (122,182) | 121,752 (123,309) |  |  |  |
| W6 random-read | MB/s | 95.1 (105) |  | 91.4 (94.2) | 70.3 (78.6) | 5.82 (6.00) |  |  |  |
| W7 copy | MB/s | 457 (478) |  | 101 (102) | 135 (135) | 129 (130) |  |  |  |
| W8 delete | ops/s | 12,210 (12,544) |  | 9,482 (9,643) | 6,996 (7,085) | 7,792 (8,119) | 1,869 (1,982) | 1,406 (1,453) |  |

Peak memory of the process in MiB: fsfast 113, reference 51, opendal 1,268, ftplib 120, pycurl 127.

### Against the fastest competitor (medians)

| target | workload | fastest competitor | fsfast / competitor |
|---|---|---|---|
| ftp | W1 seq-read | pycurl | 1.39x |
| ftp | W1 seq-read-open | ftplib | 1.56x |
| ftp | W1 seq-get | ftplib | 0.99x (slower) |
| ftp | W2 seq-write | ftplib | 1.61x |
| ftp | W3 small-read | pycurl | 1.41x |
| ftp | W4 small-write | pycurl | 1.26x |
| ftp | W5 metadata-info | reference | 0.36x (slower) |
| ftp | W5 metadata-ls | opendal | 0.69x (slower) |
| ftp | W5 metadata-find | opendal | 0.48x (slower) |
| ftp | W6 random-read | opendal | 0.63x (slower) |
| ftp | W7 copy | ftplib | 1.05x |
| ftp | W8 delete | pycurl | 1.84x |
| ftp-list | W1 seq-read | pycurl | 1.23x |
| ftp-list | W1 seq-read-open | ftplib | 1.60x |
| ftp-list | W1 seq-get | ftplib | 1.13x |
| ftp-list | W2 seq-write | reference | 1.29x |
| ftp-list | W3 small-read | pycurl | 1.09x |
| ftp-list | W4 small-write | pycurl | 1.24x |
| ftp-list | W5 metadata-info | reference | 1.42x |
| ftp-list | W5 metadata-ls | pycurl | 0.81x (slower) |
| ftp-list | W5 metadata-find | pycurl | 0.73x (slower) |
| ftp-list | W6 random-read | opendal | 0.80x (slower) |
| ftp-list | W7 copy | ftplib | 1.21x |
| ftp-list | W8 delete | opendal | 1.04x |
| ftp-tls | W1 seq-read | pycurl | 0.80x (slower) |
| ftp-tls | W1 seq-read-open | ftplib | 1.10x |
| ftp-tls | W1 seq-get | pycurl | 0.74x (slower) |
| ftp-tls | W2 seq-write | pycurl | 1.19x |
| ftp-tls | W3 small-read | pycurl | 2.03x |
| ftp-tls | W4 small-write | pycurl | 1.87x |
| ftp-tls | W5 metadata-info | ftplib | 0.57x (slower) |
| ftp-tls | W5 metadata-ls | pycurl | 1.02x |
| ftp-tls | W5 metadata-find | ftplib | 0.99x (slower) |
| ftp-tls | W6 random-read | ftplib | 16.48x |
| ftp-tls | W7 copy | ftplib | 1.52x |
| ftp-tls | W8 delete | pycurl | 1.96x |
| ftp-list-tls | W1 seq-read | ftplib | 0.93x (slower) |
| ftp-list-tls | W1 seq-read-open | pycurl | 1.04x |
| ftp-list-tls | W1 seq-get | pycurl | 0.86x (slower) |
| ftp-list-tls | W2 seq-write | ftplib | 1.03x |
| ftp-list-tls | W3 small-read | pycurl | 1.36x |
| ftp-list-tls | W4 small-write | pycurl | 1.19x |
| ftp-list-tls | W5 metadata-info | ftplib | 4.45x |
| ftp-list-tls | W5 metadata-ls | pycurl | 0.81x (slower) |
| ftp-list-tls | W5 metadata-find | pycurl | 0.81x (slower) |
| ftp-list-tls | W6 random-read | opendal | 1.04x |
| ftp-list-tls | W7 copy | ftplib | 3.39x |
| ftp-list-tls | W8 delete | opendal | 1.29x |

Note: on ftp, aioftp, aria2c, opendal, reference had errors.

Note: on ftp-tls, curl, opendal, reference had errors.

Note: on ftp-list-tls, curl, reference had errors.

