<?php
// Date strings, formats, zones, and the date classes.
date_default_timezone_set('Europe/Paris');

echo "--- strtotime\n";
$texts = <<<'END'
now
today
midnight
noon
tomorrow
yesterday noon
tomorrow 14:30
2008-06-30
2008-6-3
2008/06/30
08-06-30
2008-06
20080630
20080630T101112
20080630101112
5/17/2006
5/17
17-5-2006
17.5.2006
17.5.06
30-6-08
30-June 2008
22DEC78
14 III 1879
1 July
17 Apr
June 2008
DEC1978
March 1879
July 1st, 2008
April 17, 1790
April 17
Apr 17 10:30
May-09-78
May.9.78
78-Dec-22
1814-MAY-17
1978
2010
May
2008-07-01T22:35:17
2008-07-01T22:35:17.02
2008-07-01T22:35:17Z
2008-07-01T22:35:17.123456+02:00
2008-07-01 22:35:17 -0330
2008-07-01 22:35 Europe/Paris
2008-07-01 22:35:17 EST
2008-07-01 22:35:17 CEST
2008-07-01 22:35:17 America/New_York
10/Oct/2000:13:55:36 -0700
2008:08:07 18:11:31
2008.197
2008197
2008W27
2008-W28-3
2008W273
@1215282385
@-100
@1215282385.5
@86400 +1 day
10am
10:30am
10:30:45 pm
12am
12 a.m.
12:15 p.m.
4 am
t0222
T10:30
10:30
10.30
10:30:45.5
+1 day
-1 day
+2 weeks
+1 week 2 days 4 hours 2 seconds
2 days ago
1 month ago
+1 month -1 day
next month
last month
last year
next year
this week
next week
last week
monday
Monday next week
next monday
last monday
last friday
this friday
friday
wednesday
wed
tuesday
tues
saturday this week
sunday
sunday last week
sunday next week
first monday of january 2008
last friday of next month
second tuesday of march 2021
last wed of
first sat of July 2008
first day of next month
last day of february 2024
last day of february
first day of january 2008
first day of
last day of next month noon
first day of next month midnight
+3 weekdays
-3 weekdays
+10 weekdays
1 weekday ago
2021-05-08 +1 weekday
2021-05-08 -1 weekday
2021-05-09 +7 weekdays
back of 7pm
front of 7pm
back of 19
front of 5am
2021-01-31 +1 month
2024-02-29 +1 year
2021-02-30
2021-13-01
2021-00-00
0000-00-00 00:00:00
2021-02-28 24:00
2021-02-28 25:00
2021-03-28 02:30 Europe/Paris
2021-10-31 02:30 Europe/Paris
2021-03-27 02:30 Europe/Paris +1 day
2021-03-28 01:30 Europe/Paris +1 hour
2021-10-31 01:30 Europe/Paris +2 hours
Sat, 13 Mar 2010 11:30 GMT
Sat, 13 Mar 2010 11:30:00 +0100
Mon, 15 Aug 2005 15:52:01 +0000
Monday, 15-Aug-05 15:52:01 UTC
Mon Aug 15 15:52:01 2005
Thu Jan  1 00:00:00 1970
Sat Mar 13 2010
13 Mar 2010 11:30 PM
2010-03-13 next monday
2010-03-13 monday
2010-03-15 monday
2010-03-15 next monday
2010-03-15 last monday
2010-03-15 this monday
2010-03-14 sunday
2010-03-14 monday this week
2010-03-14 sunday this week
2010-03-17 sunday this week
2010-03-17 last week
2010-03-17 +1 week monday
2010-03-17 monday +1 week
2010-03-17 10:00 monday
2010-03-17 monday 10:00
2010-03-17 10:00 next monday
2010-03-17 10:00 tomorrow
2010-03-17 tomorrow 10:00
2010-03-17 10:00 noon
2010-03-17 +2 monday
2010-03-17 -2 monday
2010-03-17 third monday
2010-03-17 2 mondays ago
2010-03-17 8 fridays
first monday
12 months ago
sixth month
next sat
eighth day
+1 fortnight
+2 sec
+90 min
+36 hours
-1 years
1 year 2 months 3 days
- 1 day
+ 1 day
--1 day
+-1 day
yesterday 04:00
04:00 yesterday
2008-06-30 garbage
garbage
2008-06-30 2009-01-01
10:00 11:00
10:00 UTC CET
2010-03-17 GMT+2
2010-03-17 GMT+02:00
2010-03-17 UTC-5
2010-03-17 10:00 +2
2010-03-17 10:00 +2 days
2010-03-17 10:00+02
2010-03-17 10:00 (PST)
2010-03-17 A
2010-03-17T10:00:00z
2010-03-17 Etc/GMT+5
2010-03-17 Asia/Kolkata
2010-03-17 Nowhere/City
12.12.12
1.2.2003 4:05
2003-2-1 4:5:6
11 Oct
11 October 2012 5pm
October 11th 2012 5pm
Oct 5, 5:30pm
Oct 5 2012 5:30pm
5 October
2012-10-05 5:30:15PM
2012-10-05T5:30
1 1 2012
2/3
12/22/78
1/17/2006
1/17/6
2008-6
11/11/11 11:11
+1 msec
+1500 msec
+3 usec
2010-W01
2009-W53-7
2010-060
10000-01-01
+12345-01-01
-0044-03-15
0044-03-15
1969-12-31 23:59:59 UTC
1900-01-01
2500-07-01 12:00 America/New_York
9999-12-31 23:59:59
first day of this month
last day of previous month
last sunday of march 2025
noon tomorrow
tomorrow noon
midnight monday
monday noon
next year january 1st
1st january
1st of january
the first day
END;
$base = 1268841906; // 2010-03-17 16:05:06 UTC
foreach (['UTC', 'America/New_York'] as $zone) {
    date_default_timezone_set($zone);
    foreach (explode("\n", $texts) as $text) {
        $ts = strtotime($text, $base);
        echo "[$text] ", $ts === false ? 'false' : date('D Y-m-d H:i:s T', $ts), "\n";
    }
}

echo "--- formats and zones\n";
date_default_timezone_set('Europe/Paris');
$t=[0,1268841906,-86400*400,1709164800,951782400,-62167219200,253402300800,1635643800,1625140800,-100000000000];
$f=str_split('dDjlNSwzWFmMntLoXxyYaABgGhHisuveIOPpTZcrU'); 
foreach($t as $x){ foreach(['Europe/Paris','America/St_Johns','UTC','Asia/Kolkata','Africa/Casablanca','Pacific/Apia'] as $z){ $d=(new DateTimeImmutable("@$x"))->setTimezone(new DateTimeZone($z)); foreach($f as $c) echo $c,'=',$d->format($c),' '; echo "\n"; } date_default_timezone_set('Europe/Paris'); foreach($f as $c) echo date($c,$x),'|',gmdate($c,$x),' '; echo "\n"; }
echo date('\Y\\\\Y \a\t jS', 1797940800),"\n" === 1 ?: '';
foreach([[0,0,0,1,1,2000],[25,61,61,13,32,2020],[-1,-1,-1,-1,-1,2020],[0,0,0,2,30,99],[1,2,3,4,5,69],[0,0,0,0,0,0]] as $a) echo mktime(...$a),' ',gmmktime(...$a),"\n";
var_dump(checkdate(2,29,2023),checkdate(2,29,2024),checkdate(13,1,2000),idate('y',0),idate('Y',0),idate('t',86400*45));
print_r(getdate(1268841906)); print_r(localtime(1268841906,true)); print_r(localtime(1268841906));
var_dump(date_default_timezone_set('Nope/x'),date_default_timezone_get());
try { idate('yy'); } catch(ValueError $e){ echo $e->getMessage(),"\n"; } try { idate('q'); } catch(ValueError $e){ echo $e->getMessage(),"\n"; }
var_dump(timezone_name_from_abbr('CET'),timezone_name_from_abbr('',3600,0),timezone_name_from_abbr('xx'),timezone_name_from_abbr('EST'),timezone_name_from_abbr('',-18000,0),timezone_name_from_abbr('',19800,0));
foreach(['est','edt','cst','cdt','mst','mdt','pst','pdt','akst','akdt','hst','hdt','ast','adt','nst','ndt','gmt','bst','wet','west','cet','cest','eet','eest','msk','msd','ist','pkt','hkt','jst','kst','sast','cat','eat','wat','aest','aedt','acst','acdt','awst','nzst','nzdt','z','utc','a','m','n','y'] as $a){ $z=new DateTimeZone($a); echo $a,' ',$z->getName(),' ',$z->getOffset(new DateTime('@0')),' ',(new DateTime('@0'))->setTimezone($z)->format('I T e'),' ',timezone_name_from_abbr($a),"\n"; }

echo "--- daylight saving\n";
date_default_timezone_set('Europe/Paris');
foreach (['+1 hour', '+2 hours', '+90 minutes', '-1 hour', '+1 day'] as $by) {
    foreach (['2021-10-31 01:30', '2021-10-31 03:30', '2021-03-28 01:30', '2021-03-28 03:30', '2021-10-30 02:30'] as $from) {
        echo "$from $by ", (new DateTime($from))->modify($by)->format('c'), ' ', date('c', strtotime("$from $by")), "\n";
    }
}
$d = new DateTime('2021-10-31 01:30');
echo $d->add(new DateInterval('PT2H'))->format('c'), ' ', $d->setTime(2, 30)->format('c'), "\n";

echo "--- classes\n";
function t($f){ try { $r=$f(); if ($r instanceof DateTimeInterface) echo get_class($r),' ',$r->format('Y-m-d H:i:s.u T e'),"\n"; else var_dump($r);} catch(Throwable $e){ echo get_class($e),': ',$e->getMessage(),"\n"; } }
$pairs=[['2021-01-31','2021-03-01'],['2021-03-01','2021-01-31'],['2020-02-29','2021-02-28'],['2021-02-28','2020-02-29'],['2000-01-01','2024-12-31 23:59:59'],['2021-05-31','2021-06-30'],['2021-06-30','2021-05-31'],['2021-12-31','2022-03-01 12:00'],['2022-03-01 12:00','2021-12-31'],['2021-03-27 12:00','2021-03-28 12:00'],['2021-10-30 12:00','2021-10-31 11:00'],['2021-10-31 00:30','2021-10-31 12:00'],['2021-03-28 00:30','2021-03-28 12:00'],['2021-10-30 02:30','2021-10-31 03:30'],['2021-01-01 10:00:00.5','2021-01-02 09:00:00.25'],['2021-01-01 UTC','2021-01-01 Asia/Tokyo'],['2021-01-31 12:00 UTC','2021-03-01 +05:00'],['2021-07-01 EST','2022-01-01 UTC'],['2016-08-31','2016-10-01'],['2021-10-31 23:00','2020-02-29 01:00']];
foreach($pairs as [$a,$b]) { $i=(new DateTime($a))->diff(new DateTimeImmutable($b)); echo "$a | $b: ",$i->format('%R %y %m %d %h %i %s %F %a %%  %Y-%M-%D %H:%I:%S %r %f %z'),"\n"; }
t(fn()=>new DateTime('garbage')); t(fn()=>new DateTime('2021-02-30 25:00')); t(fn()=>new DateTimeZone('Mars/X')); t(fn()=>new DateInterval('xx'));
foreach(['P1Y2M3DT4H5M6S','P2W','P1W2D','PT36H','P0001-02-03T04:05:06','P','PT','P1M1Y','P1.5D','PT0S','P99999D'] as $s) t(fn()=>(new DateInterval($s))->format('%y %m %d %h %i %s %a'));
foreach ([new DateTime('2021-05-05 10:00:00.123456 +02:00'), new DateTimeImmutable('2021-05-05 EST'), new DateTimeZone('America/New_York'), new DateInterval('P1D'), (new DateTime('2021-01-01'))->diff(new DateTime('2021-02-03'))] as $o) print_r($o);
print_r(DateInterval::createFromDateString('3 days ago'));
echo json_encode([new DateTime('2021-05-05'), new DateTimeZone('UTC'), new DateInterval('P1D')]),"\n";
var_export(new DateTime('2021-05-05')); var_export(new DateTimeZone('+02:00')); var_export(new DateInterval('PT5M')); echo "\n";
print_r(new DateTimeImmutable('2021-05-05')); print_r((array)new DateTime('2021-05-05')); print_r(get_object_vars(new DateTime('2021-05-05')));
foreach ([new DateTime('2021-05-05'), new DateTimeZone('EST'), new DateTimeImmutable('2021-05-05 12:00 Asia/Tokyo')] as $o) { $s = serialize($o); echo $s, "
"; var_dump(unserialize($s) == $o); }
foreach ([new DateInterval('P1Y'), DateInterval::createFromDateString('2 weeks')] as $o) { echo serialize($o), "
"; print_r(unserialize(serialize($o))); }
$a=new DateTime('2021-05-05'); $b=new DateTimeImmutable('2021-05-05'); $c=new DateTime('2021-05-06'); var_dump($a==$b,$a<$c,$c>$b,$a<=>$c,max($a,$c)->format('c'));
$d=new DateTime('2021-01-31'); $e=$d->modify('+1 month'); var_dump($d===$e,$d->format('c')); $i=new DateTimeImmutable('2021-01-31'); $j=$i->modify('+1 month'); var_dump($i===$j,$i->format('c'),$j->format('c'));
t(fn()=>$i->add(new DateInterval('P1M'))); t(fn()=>$i->sub(new DateInterval('P1M1DT1H'))); t(fn()=>$i->add(DateInterval::createFromDateString('last day of next month'))); t(fn()=>$i->setISODate(2020,53,7)); t(fn()=>$i->setDate(2020,14,35)); t(fn()=>$i->setTime(25,61,61,5)); t(fn()=>$i->setTimestamp(0)); t(fn()=>$i->setTimezone(new DateTimeZone('+05:30')));
t(fn()=>$i->modify('garbage')); t(fn()=>date_modify(new DateTime('2021-01-01'),'garbage')); t(fn()=>date_create('garbage')); t(fn()=>date_create('2021-01-01')); t(fn()=>timezone_open('x/y')); t(fn()=>date_diff(date_create('2021-01-01'),date_create('2021-01-05'))->days); t(fn()=>date_interval_format(new DateInterval('P1D'),'%d'));
class MyD extends DateTime { public $x=5; } $m=new MyD('2021-01-01'); print_r($m); t(fn()=>MyD::createFromFormat('Y-m-d H:i:s','2021-01-02 03:04:05')); echo serialize($m),"\n"; print_r(unserialize(serialize($m)));
t(fn()=>DateTime::createFromInterface($i)); t(fn()=>DateTimeImmutable::createFromMutable($a)); t(fn()=>DateTime::createFromTimestamp(1.5)); t(fn()=>DateTimeImmutable::createFromTimestamp(-5)); t(fn()=>DateTimeImmutable::createFromTimestamp(-1.25)->getMicrosecond()); t(fn()=>$i->setMicrosecond(1000000)); t(fn()=>$i->getOffset());
foreach([[$i,new DateInterval('P1W'),3],[$i,new DateInterval('P1W'),new DateTime('2021-03-01')],[$i,new DateInterval('P1W'),new DateTime('2021-02-14'),DatePeriod::INCLUDE_END_DATE],[$i,new DateInterval('P1W'),2,DatePeriod::EXCLUDE_START_DATE],[new DateTime('2021-01-01'),new DateInterval('PT12H'),2,3]] as $args){ $p=new DatePeriod(...$args); foreach($p as $k=>$x) echo $k,' ',get_class($x),' ',$x->format('c'),"\n"; var_dump($p->recurrences,$p->getRecurrences(),$p->include_start_date,$p->getEndDate()?->format('c')); }
print_r(new DatePeriod(new DateTime('2021-01-01'),new DateInterval('P1D'),1)); foreach(DatePeriod::createFromISO8601String('R2/2012-07-01T00:00:00Z/P7D') as $x) echo $x->format('c'),"\n"; t(fn()=>DatePeriod::createFromISO8601String('zzz')); t(fn()=>DatePeriod::createFromISO8601String('R2/P7D'));
print_r((new DateTimeZone('Europe/Paris'))->getTransitions(1600000000,1650000000)); print_r((new DateTimeZone('Europe/Paris'))->getLocation()); var_dump(count((new DateTimeZone('Europe/Paris'))->getTransitions()),(new DateTimeZone('+01:00'))->getTransitions());
echo count(DateTimeZone::listIdentifiers())>400?'ok':'no',"\n"; print_r(DateTimeZone::listIdentifiers(DateTimeZone::PER_COUNTRY,'NZ')); print_r(DateTimeZone::listIdentifiers(DateTimeZone::ARCTIC|DateTimeZone::UTC));
class Bad extends DateTime { function __construct(){} } t(fn()=>(new Bad)->format('c')); print_r(new Bad); 
$x=new DateTime('2021-01-01'); $y=clone $x; $y->modify('+1 day'); echo $x->format('c'),"\n"; var_dump($x instanceof DateTimeInterface); foreach([DATE_ATOM,DATE_COOKIE,DATE_RFC3339_EXTENDED] as $c) echo $x->format($c),"\n";

echo "--- createFromFormat\n";
foreach ([['Y-m-d', '2021-05-06'],
    ['!Y-m-d', '2021-05-06'],
    ['Y-m-d|', '2021-05-06'],
    ['Y-m-d H:i:s', '2021-05-06 07:08:09'],
    ['Y-m-d H:i', '2021-05-06 07:08'],
    ['d/m/Y', '31/02/2021'],
    ['d/m/y', '01/02/69'],
    ['j-M-Y', '5-Feb-2020'],
    ['D, d M Y', 'Mon, 05 Feb 2020'],
    ['l jS F Y', 'Monday 5th February 2020'],
    ['U', '1234567890'],
    ['U.u', '1234567890.5'],
    ['Y-m-d\TH:i:sP', '2021-05-06T07:08:09+02:00'],
    ['Y-m-d H:i:s T', '2021-05-06 07:08:09 EST'],
    ['Y-m-d H:i:s e', '2021-05-06 07:08:09 Asia/Tokyo'],
    ['Y-m-d', '2021-05-06 extra'],
    ['Y-m-d+', '2021-05-06 extra'],
    ['Y-m-d H:i:s', '2021-05-06'],
    ['Y-m-d', '2021-13-01'],
    ['z Y', '45 2020'],
    ['Y z', '2020 45'],
    ['Y-m-d ??', '2021-05-06 ab'],
    ['Y-m-d *', '2021-05-06 word'],
    ['Y#m#d', '2021/05.06'],
    ['Y-m-d H:i:s.u', '2021-05-06 07:08:09.123'],
    ['Y-m-d H:i:s.v', '2021-05-06 07:08:09.123'],
    ['X-m-d', '+2021-05-06'],
    ['Y-m-d G', '2021-05-06 7'],
    ['Ymd', '20210506'],
    ['YmdHis', '20210506070809'],
    ['Y;m', '2021;05'],
    ['Y m', "2021  05"],
    ['Y-m-d', '']] as [$format, $text]) {
    $d = DateTime::createFromFormat($format, $text);
    // What is not given comes from the current time.
    $show = strpbrk($format, 'HhGgU!|') ? 'Y-m-d H:i:s.u T' : 'Y-m T';
    echo "$format | $text: ", $d ? $d->format($show) : 'false', ' ', json_encode(DateTime::getLastErrors()), "\n";
}
foreach(['2006-12-12 10:00:00.5','2006-12-12 10:00:00.5 +1 week +1 hour','2021-02-30','xx','10:00 EDT','last monday of next month','+3 weekdays','2021-01-01T00:00:00Z','first day of next month','','2021-05-05 Europe/Paris', '24:30','next year ago'] as $s) print_r(date_parse($s));
print_r(date_parse_from_format('j.n.Y H:iP', '6.1.2009 13:00+01:00'));
