<?php // foreach state across exceptions, finally, and generator suspension.
class D{public $n;function __construct($n){$this->n=$n;}function __destruct(){echo "~",$this->n,"\n";}}
function boom(){throw new RuntimeException("x");}
foreach([1,2,3] as $o){ try{ foreach([10,20] as $i){ boom(); } }catch(Exception $e){ echo $o; } } echo "\n";
foreach([1,2,3] as $o){ try{ foreach([10,20] as $i){ if($i==20) boom(); echo $i; } }catch(LogicException $e){}catch(RuntimeException $e){ echo $o; } finally { echo 'f'; } } echo "\n";
function g(){ foreach([1,2] as $a){ foreach(['x','y'] as $b){ yield $a.$b; } } }
foreach(g() as $k=>$v) echo $k,$v,' '; echo "\n";
function br(){ for($i=0;$i<3;$i++){ try{ if($i==1) break; echo "b$i"; } finally { echo "F$i"; } } echo "\n"; }
br();
function co(){ foreach([1,2,3] as $i){ try{ try{ if($i==2) continue; echo "c$i"; } finally { echo "I$i"; } } finally { echo "O$i"; } } echo "\n"; } co();
function br2(){ foreach([1,2] as $a){ foreach([5,6] as $b){ try { echo $a,$b; break 2; } finally { echo "fin"; } } } echo "\n"; } br2();
function rt(){ foreach([1,2] as $a){ try { return $a; } finally { echo "rf"; foreach([7,8] as $z) echo $z; } } } echo rt(),"\n";
function ov(){ foreach([1,2] as $a){ try { throw new Exception("lost"); } finally { return "ov"; } } } echo ov(),"\n";
function ce(){ try { try { throw new Exception("a"); } finally { try { throw new Exception("b"); } catch(Exception $e){ echo $e->getMessage(); } } } catch(Exception $e){ echo $e->getMessage(),"\n"; } } ce();
$a=[1,2,3]; foreach($a as &$v){ $v*=2; if(count($a)<5) $a[]=9; } unset($v); echo implode(',',$a),"\n";
$b=$a; $b[0]='z'; echo $a[0],$b[0],"\n";
function gen(){ try { foreach([1,2,3] as $x){ $r = yield $x; echo "[$r]"; } } finally { echo "gfin\n"; } }
$g=gen(); echo $g->current(); echo $g->send('A'); unset($g); echo "after\n";
$g=(function(){ try { yield 1; } catch(Exception $e){ echo "caught ",$e->getMessage(),"\n"; yield 99; } })(); $g->current(); echo $g->throw(new Exception("in")),"\n";
