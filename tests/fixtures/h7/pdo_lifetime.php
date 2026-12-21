<?php // PDO handles follow object lifetime; error and fetch modes.
@unlink('__DB__'); $f='sqlite:__DB__';
$a=new PDO($f); $a->exec('create table t(n int)'); $a->beginTransaction(); $a->exec('insert into t values(1)'); $a=null;
$b=new PDO($f); echo $b->query('select count(*) from t')->fetchColumn(),"\n"; $b->beginTransaction(); $b->exec('insert into t values(2)');
$s=$b->prepare('select count(*) c from t'); $b=null; $s->execute(); echo $s->fetchColumn(),"\n"; $s=null;
$c=new PDO($f); echo $c->query('select count(*) from t')->fetchColumn(),"\n";
function lost($f){ $p=new PDO($f); $p->beginTransaction(); $p->exec('insert into t values(9)'); throw new Exception('x'); } try{lost($f);}catch(Exception $e){unset($e);} 
$c->exec('insert into t values(3)'); echo $c->query('select count(*) from t')->fetchColumn(),"\n";
for($i=0;$i<20000;$i++){ $q=$c->prepare('select 1'); } echo "many\n";
class H{public $db;public $me;function __construct($d){$this->db=$d;$this->me=$this;}} $h=new H(new PDO($f)); $h->db->beginTransaction(); $h->db->exec('insert into t values(7)'); $h=null; gc_collect_cycles(); $c->exec('insert into t values(4)'); echo $c->query('select count(*) from t')->fetchColumn(),"\n";
$q=$c->prepare('select :a as a, :b as b'); $q->execute([':a'=>'x','b'=>2]); $o=$q->fetch(PDO::FETCH_OBJ); echo get_class($o),$o->a,$o->b,"\n";
$c->setAttribute(PDO::ATTR_DEFAULT_FETCH_MODE,PDO::FETCH_OBJ); foreach($c->query('select n from t order by n') as $r) echo $r->n; echo "\n";
$c2=new PDO('sqlite::memory:',null,null,[PDO::ATTR_ERRMODE=>PDO::ERRMODE_SILENT,PDO::ATTR_DEFAULT_FETCH_MODE=>PDO::FETCH_NUM]); var_dump($c2->exec('bad'),$c2->query('bad')); echo $c2->errorCode(),count($c2->query('select 1,2')->fetch()),"\n";
try{ clone $c; }catch(Error $e){ echo $e->getMessage(),"\n"; }
