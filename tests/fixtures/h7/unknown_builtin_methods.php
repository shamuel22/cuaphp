<?php // unknown members of built-in classes raise Error.
$x=new DateTimeImmutable('2020-01-02'); class U{public int $a=1; function m(int $q){}}
$c=new ReflectionClass('U');
foreach([$x,new DateTime,new DateTimeZone('UTC'),new DateInterval('P1D'),new ArrayObject([1]),new SplStack,new SplQueue,$c,$c->getMethod('m'),$c->getProperty('a'),$c->getMethod('m')->getParameters()[0],$c->getProperty('a')->getType(),new DOMDocument,new PDO('sqlite::memory:'),(new PDO('sqlite::memory:'))->prepare('select 1')] as $o){ try{ $o->bogusMethod(); echo "BAD\n"; }catch(Error $e){ echo $e->getMessage(),"\n"; } }
try{ PDO::NOPE; }catch(Error $e){ echo $e->getMessage(),"\n"; } echo PDO::FETCH_OBJ, DateTimeInterface::ATOM,"\n";
foreach(new ArrayObject(['a'=>1,2]) as $k=>$v) echo $k,$v; $s=new SplStack; $s->push(1);$s->push(2); foreach($s as $v) echo $v; echo "\n";
