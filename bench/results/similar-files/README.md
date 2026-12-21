# Do the reads of one file predict those of a similar one?

2026-12-19. **No.** The question was whether fsfast could remember where a
program read in one file and fetch the same places of the next one early. We
asked for at least 80 % of the bytes with at most 20 % fetched in vain.

`layouts.py` writes down where the columns of Parquet files lie, `predict.py`
guesses each file's reads from those of the file before it, for 24 choices of
one to three columns. A piece counts as guessed only when all of it is there.
"Margin" is what is fetched around each guess, as a part of its length. These
are calculations from file layouts, not timed reads.

## Real files

New York yellow taxi trips, the twelve months of 2024 (50 to 64 MB, 3 or 4 row
groups; only the footers were read, 102,116 bytes). The best guess finds 47 %
of the bytes and fetches 77 % in vain.

| files | guess | margin | bytes guessed | fetched in vain |
|---|---|---|---|---|
| taxi trips by month | same place | 2% | 6% | 52% |
| taxi trips by month | same place | 8% | 22% | 58% |
| taxi trips by month | same place | 25% | 40% | 83% |
| taxi trips by month | scaled by size | 2% | 2% | 82% |
| taxi trips by month | scaled by size | 8% | 5% | 90% |
| taxi trips by month | scaled by size | 25% | 14% | 116% |
| taxi trips by month | same distances from the last read | 2% | 10% | 46% |
| taxi trips by month | same distances from the last read | 8% | 30% | 52% |
| taxi trips by month | same distances from the last read | 25% | 47% | 77% |

## Made-up files

Ten files a family, pyarrow 26.0.1. Only files with the same number of rows pass.

| files | guess | margin | bytes guessed | fetched in vain |
|---|---|---|---|---|
| same number of rows | same place | 2% | 57% | 7% |
| same number of rows | same place | 8% | 94% | 18% |
| same number of rows | same place | 25% | 97% | 47% |
| same number of rows | scaled by size | 2% | 75% | 6% |
| same number of rows | scaled by size | 8% | 97% | 17% |
| same number of rows | scaled by size | 25% | 99% | 47% |
| same number of rows | same distances from the last read | 2% | 73% | 7% |
| same number of rows | same distances from the last read | 8% | 96% | 17% |
| same number of rows | same distances from the last read | 25% | 98% | 47% |
| rows vary by 10 % | same place | 2% | 55% | 11% |
| rows vary by 10 % | same place | 8% | 84% | 21% |
| rows vary by 10 % | same place | 25% | 91% | 50% |
| rows vary by 10 % | scaled by size | 2% | 4% | 72% |
| rows vary by 10 % | scaled by size | 8% | 11% | 80% |
| rows vary by 10 % | scaled by size | 25% | 23% | 103% |
| rows vary by 10 % | same distances from the last read | 2% | 58% | 11% |
| rows vary by 10 % | same distances from the last read | 8% | 87% | 21% |
| rows vary by 10 % | same distances from the last read | 25% | 91% | 50% |
| rows vary by half | same place | 2% | 27% | 13% |
| rows vary by half | same place | 8% | 62% | 21% |
| rows vary by half | same place | 25% | 76% | 45% |
| rows vary by half | scaled by size | 2% | 4% | 73% |
| rows vary by half | scaled by size | 8% | 4% | 80% |
| rows vary by half | scaled by size | 25% | 12% | 101% |
| rows vary by half | same distances from the last read | 2% | 42% | 11% |
| rows vary by half | same distances from the last read | 8% | 69% | 19% |
| rows vary by half | same distances from the last read | 25% | 77% | 44% |
| rows vary by half, one group | same place | 2% | 0% | 61% |
| rows vary by half, one group | same place | 8% | 1% | 69% |
| rows vary by half, one group | same place | 25% | 1% | 88% |
| rows vary by half, one group | scaled by size | 2% | 40% | 10% |
| rows vary by half, one group | scaled by size | 8% | 68% | 18% |
| rows vary by half, one group | scaled by size | 25% | 93% | 45% |
| rows vary by half, one group | same distances from the last read | 2% | 0% | 55% |
| rows vary by half, one group | same distances from the last read | 8% | 0% | 62% |
| rows vary by half, one group | same distances from the last read | 25% | 6% | 80% |
