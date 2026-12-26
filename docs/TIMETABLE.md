# Indian timetable

`scripts/import-timetable.py` loads 9,883 stations and 15,159 running passenger trains into a migrated database. It needs Python and `psql`, takes about ten seconds, and can be run again to replace the timetable. Existing bookings are not changed.

```sh
DATABASE_URL=postgres://... scripts/import-timetable.py
```

The [AWS site](AWS_DEPLOYMENT.md) runs the same script as a task inside its private network.

## Source and licence

The data is [RailGrid India](https://github.com/134shubhamyadav/railgrid-india), snapshot 2026.12.15, downloaded at a fixed version and checked by SHA-256. It is independent of Indian Railways, CRIS and IRCTC. Its software is MIT licensed, but the authors ask for a [review of the data terms](https://github.com/134shubhamyadav/railgrid-india/blob/main/docs/LICENSE_AND_DATA_USAGE.md) before commercial redistribution because parts were collected from a public website. This repository therefore contains the importer and not the data. Get a licensed timetable before a public launch.

## What is real and what is estimated

| Item | Basis |
| --- | --- |
| Stations, trains, stops, times and running days | The source, checked for order. 147 trains with unusable times are skipped, and parcel trains are left out |
| Classes | The source where believable. For 3,225 trains it lists none, or first class alone, so usual classes for that kind of train are used and `classes_assumed` is true |
| Distance between stops | The published length of the whole journey, shared along the straight lines between stations |
| Coaches and berths | A usual number for each class in `coach_plans`, not the actual rake |
| Fares | A sample price for class and distance, not an official tariff |

## How it works

Search reads the repeating timetable. A dated train and its berths are created by the first booking, because creating every train for every open date would need hundreds of millions of rows. The run ID contains the train number and start date, so it is the same before and after. Booking opens 60 days ahead. `origin_date` in a search is the day the passenger boards, so a train that started the day before is included.

Seat number `103041` means class 1, coach 3, berth 41, shown as S3-41.
